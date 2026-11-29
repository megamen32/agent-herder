import base64
from contextlib import ExitStack, redirect_stdout
import hashlib
import importlib
import io
import json
from pathlib import Path
import tempfile
import time
import unittest
from unittest.mock import patch

dev = importlib.import_module("dev-release")
owner = importlib.import_module("rollout-candidate")
rollout = dev.load_rollout_node()

LIVE, OLD, NEXT = "a" * 40, "b" * 40, "c" * 40


class RestorePointTests(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        self.catalog = self.root / "fleet"
        self.release = self.release_dir(LIVE)
        self.old = self.release_dir(OLD)
        self.current = self.catalog / "current"
        self.current.symlink_to(self.release)
        self.config = self.catalog / "node-config.json"
        self.config.write_text(json.dumps({"sourceSha": LIVE, "nodeBin": "/usr/bin/node"}))
        self.backup = self.catalog / f"node-config-before-{LIVE[:8]}.json"
        self.backup.write_text(json.dumps({"sourceSha": OLD}))
        self.dropin = self.root / "10-release-exec.conf"
        self.dropin.write_bytes(rollout.systemd_release_content("/usr/bin/node", self.release, LIVE))
        self.canonical = self.dropin.with_name(rollout.CANONICAL_DROPIN)
        self.canonical.write_bytes(b"[Service]\nEnvironmentFile=/fake/runtime.env\n")
        self.baseline = self.catalog / f"restore-point-agent-herder.service-{LIVE}.json"
        self.proof = self.root / "proof.json"
        self.ledger = self.root / "ledger.json"
        self.settings = self.root / "settings.json"
        self.settings.write_text('{"version":1,"releaseOccupancyEnabled":true}')
        self.proof.write_text(json.dumps({"project": "fake", "owner": "owner", "token": "fake-capability", "fence": 3}))
        self.set_lease()
        self.proc = self.root / "proc"
        self.proc.mkdir()
        stack.enter_context(patch.dict("os.environ", {"AGENT_HERDER_RELEASE_LEASES": str(self.ledger),
                                                     "AGENT_HERDER_RUNTIME_SETTINGS_PATH": str(self.settings)}))
        stack.enter_context(patch.object(dev, "PROC_ROOT", self.proc))
        stack.enter_context(patch.object(dev, "release_dropin", return_value=self.dropin))
        stack.enter_context(patch.object(dev, "load_rollout_node", return_value=rollout))
        self.owner = stack.enter_context(patch.object(owner, "owner_process_identity", return_value=(
            42, "1234", ("/usr/bin/node", str(self.release / "dist/index.js")))))
        self.listener = stack.enter_context(patch.object(owner, "owner_listens", return_value=True))
        self.http = stack.enter_context(patch.object(rollout, "http_status", return_value=200))

    def set_lease(self, **changes):
        lease = {"owner": "owner", "fence": 3, "expiresAt": int(time.time() * 1000) + 60000,
                 "deploymentTarget": {"fleetDir": str(self.catalog), "unit": "agent-herder.service"},
                 "tokenHash": hashlib.sha256(b"fake-capability").hexdigest(), **changes}
        self.ledger.write_text(json.dumps({"version": 1, "projects": {"fake": {"lease": lease}}}))

    def release_dir(self, sha):
        release = self.catalog / "releases" / sha
        (release / "dist").mkdir(parents=True)
        (release / "dist/index.js").write_bytes(sha.encode())
        return release

    def run_cli(self, *command, proof=True):
        flags = ["--catalog", str(self.catalog), "--state-dir", str(self.root / "state")]
        if proof:
            flags.extend(["--release-proof", str(self.proof)])
        output = io.StringIO()
        with redirect_stdout(output):
            self.assertEqual(dev.main([*flags, *command]), 0)
        return json.loads(output.getvalue())

    def refresh(self, *flags, proof=True):
        return self.run_cli("restore-point", "--expect-live", LIVE, *flags, proof=proof)

    def test_dry_run_checks_health_without_writes_or_proof(self):
        self.assertEqual(self.refresh(proof=False)["state"], "planned")
        self.assertFalse(self.baseline.exists())
        self.assertFalse((self.catalog / ".dev-release.lock").exists())
        self.assertEqual(self.http.call_count, 2)
        self.assertEqual(self.run_cli("rollback")["rollbackTo"], OLD)

    def test_atomic_pair_and_idempotent_refresh(self):
        self.assertEqual(self.refresh("--apply")["state"], "recorded")
        record = json.loads(self.baseline.read_text())
        self.assertEqual(self.baseline.stat().st_mode & 0o777, 0o600)
        self.assertEqual(record["nodeConfig"], json.loads(self.config.read_text()))
        self.assertEqual(base64.b64decode(record["systemd"]["contentBase64"]), self.dropin.read_bytes())
        self.assertEqual(base64.b64decode(record["canonicalRuntimeDropIn"]["contentBase64"]),
                         self.canonical.read_bytes())
        inode = self.baseline.stat().st_ino
        self.assertEqual(self.refresh("--apply")["state"], "unchanged")
        self.assertEqual(self.baseline.stat().st_ino, inode)
        self.assertEqual(json.loads(self.backup.read_text())["sourceSha"], OLD)

    def test_interrupted_publish_preserves_original_rollback(self):
        with patch.object(rollout.os, "replace", side_effect=OSError("interrupted")):
            with self.assertRaisesRegex(OSError, "interrupted"):
                self.refresh("--apply")
        self.assertFalse(self.baseline.exists())
        self.assertEqual(self.run_cli("rollback")["rollbackTo"], OLD)

    def test_refuses_missing_proof_expired_lease_wrong_fence_and_wrong_target(self):
        with self.assertRaisesRegex(RuntimeError, "release-proof"):
            self.refresh("--apply", proof=False)
        for changes, reason in (
            ({"expiresAt": 0}, "release_lease_not_owned_or_expired"),
            ({"fence": 4}, "release_lease_not_owned_or_expired"),
            ({"deploymentTarget": None}, "release_lease_target_mismatch"),
        ):
            with self.subTest(changes=changes):
                self.set_lease(**changes)
                with self.assertRaisesRegex(RuntimeError, reason):
                    self.refresh("--apply")
                self.assertFalse(self.baseline.exists())
        self.settings.write_text('{"version":1,"releaseOccupancyEnabled":false}')
        with self.assertRaisesRegex(RuntimeError, "release_shared_target_lease_required"):
            self.refresh("--apply")

    def test_refuses_lease_lost_during_health_probe(self):
        def probe(*args, **kwargs):
            self.set_lease(expiresAt=0)
            return 200

        self.http.side_effect = probe
        with self.assertRaisesRegex(RuntimeError, "release_lease_not_owned_or_expired"):
            self.refresh("--apply")
        self.assertFalse(self.baseline.exists())

    def test_refuses_wrong_selector_process_or_missing_entrypoint(self):
        self.current.unlink()
        self.current.symlink_to(self.old)
        with self.assertRaisesRegex(RuntimeError, "restore_point_selector_mismatch"):
            self.refresh("--apply")
        self.current.unlink()
        self.current.symlink_to(self.release)
        with patch.object(owner, "owner_process_identity", return_value=(1, "1", ("/usr/bin/node", str(self.old)))):
            with self.assertRaisesRegex(RuntimeError, "restore_point_systemd_process_mismatch"):
                self.refresh("--apply")
        (self.release / "dist/index.js").unlink()
        with self.assertRaisesRegex(RuntimeError, "restore_point_release_missing_or_aliased"):
            self.refresh("--apply")
        self.assertFalse(self.baseline.exists())

    def test_refuses_unhealthy_or_restarted_generation(self):
        self.listener.return_value = False
        with self.assertRaisesRegex(RuntimeError, "restore_point_live_unhealthy"):
            self.refresh("--apply")
        self.listener.return_value = True
        self.http.return_value = 503
        with self.assertRaisesRegex(RuntimeError, "restore_point_live_unhealthy"):
            self.refresh("--apply")
        self.http.return_value = 200
        identity = self.owner.return_value
        self.owner.side_effect = [identity, (42, "1235", identity[2])]
        with self.assertRaisesRegex(RuntimeError, "restore_point_live_changed"):
            self.refresh("--apply")
        self.assertFalse(self.baseline.exists())

    def test_noop_rollback_then_normal_rollback_after_promotion(self):
        self.refresh("--apply")
        self.assertEqual(self.run_cli("rollback")["mode"], "live-noop")
        with patch.object(rollout, "restore_install") as restore:
            self.assertEqual(self.run_cli("rollback", "--apply")["state"], "rollback_noop")
            restore.assert_not_called()
        self.assertEqual(self.current.resolve(), self.release)
        self.refresh("--archive-previous", OLD, "--apply")
        before_next = self.catalog / f"node-config-before-{NEXT[:8]}.json"
        rollout.atomic_copy(self.config, before_next)
        before_next_systemd = rollout.preserve_systemd_release_dropin(self.dropin, NEXT)
        next_release = self.release_dir(NEXT)
        self.current.unlink()
        self.current.symlink_to(next_release)
        self.config.write_text(json.dumps({"sourceSha": NEXT}))
        plan = self.run_cli("rollback")
        self.assertEqual(plan["rollbackTo"], LIVE)
        self.assertEqual(plan["dropinSnapshot"], str(before_next_systemd))
        self.assertNotIn("mode", plan)
        self.assertTrue(rollout.release_budget_admitted(len(list(self.release.parent.iterdir())), 1))

    def test_legacy_self_target_still_rejected(self):
        self.backup.write_text(json.dumps({"sourceSha": LIVE}))
        with self.assertRaisesRegex(RuntimeError, "rollback_snapshot_invalid"):
            self.run_cli("rollback")

    def test_new_promotion_backup_supersedes_an_old_point_for_same_sha(self):
        self.refresh("--apply")
        later = self.backup.with_name(f"node-config-before-{LIVE[:8]}.later.json")
        later.write_bytes(self.backup.read_bytes())
        with patch.object(dev, "rollback_candidates", return_value=[later, self.backup]):
            self.assertEqual(self.run_cli("rollback")["rollbackTo"], OLD)

    def test_archive_refuses_missing_baseline_live_target_and_references(self):
        with self.assertRaises(FileNotFoundError):
            self.refresh("--archive-previous", OLD, "--apply")
        self.refresh("--apply")
        with self.assertRaisesRegex(RuntimeError, "restore_point_archive_not_previous_target"):
            self.refresh("--archive-previous", LIVE, "--apply")
        selector = self.catalog / "other-selector"
        selector.symlink_to(self.old / "dist/index.js")
        with self.assertRaisesRegex(RuntimeError, "restore_point_archive_selector_reference"):
            self.refresh("--archive-previous", OLD, "--apply")
        selector.unlink()
        pid = self.proc / "43"
        pid.mkdir()
        (pid / "cmdline").write_bytes(b"/usr/bin/node\0" + bytes(self.old / "dist/index.js") + b"\0")
        with self.assertRaisesRegex(RuntimeError, "restore_point_archive_running_release"):
            self.refresh("--archive-previous", OLD, "--apply")
        self.assertTrue(self.old.is_dir())

    def test_archive_dry_run_and_retry_preserve_release_bytes(self):
        self.refresh("--apply")
        plan = self.refresh("--archive-previous", OLD)
        destination = Path(plan["archive"])
        self.assertEqual(plan["state"], "planned")
        self.assertFalse(destination.exists())
        inode = self.old.stat().st_ino
        self.assertEqual(self.refresh("--archive-previous", OLD, "--apply")["state"], "archived")
        self.assertFalse(self.old.exists())
        self.assertEqual(destination.stat().st_ino, inode)
        self.assertEqual((destination / "dist/index.js").read_bytes(), OLD.encode())
        self.assertEqual(self.refresh("--archive-previous", OLD, "--apply")["state"], "already_archived")


if __name__ == "__main__":
    unittest.main()
