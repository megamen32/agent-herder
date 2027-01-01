import importlib.util
import io
import json
import re
from contextlib import redirect_stdout
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("dev_release", ROOT / "deploy/fleet/dev-release.py")
MODULE = importlib.util.module_from_spec(SPEC)
assert SPEC and SPEC.loader
SPEC.loader.exec_module(MODULE)


class DevReleaseTests(unittest.TestCase):
    def test_promote_passes_explicit_settings_without_lease_ceremony(self):
        args = MODULE.parser().parse_args(["--catalog", "/tmp/herder-fleet",
            "--web-root", "/actual/web", "promote", "--sha", "a" * 40])
        command = MODULE.promote_command(args, "a" * 40, "b" * 40)
        self.assertIn(str(MODULE.RUST_ROLLOUT), command)
        self.assertNotIn("--resource-bridge", command)
        self.assertIn("agent-herder.service", command)
        self.assertNotIn("--release-proof", command)
        self.assertIn("--previous-sha", command)
        self.assertNotIn("--current", command)
        self.assertNotIn("--lease-client", command)
        self.assertIn("/actual/web", command)

    def test_status_keeps_blue_and_staged_green_without_mutation(self):
        with tempfile.TemporaryDirectory() as raw:
            catalog = Path(raw); blue, green = "b" * 40, "a" * 40
            (catalog / "releases" / blue).mkdir(parents=True); (catalog / "releases" / green).mkdir()
            (catalog / "current").symlink_to(catalog / "releases" / blue)
            (catalog / "node-config.json").write_text(json.dumps({"sourceSha": blue}))
            args = MODULE.parser().parse_args(["--catalog", raw, "status"])
            self.assertEqual(MODULE.status(args), 0); self.assertEqual(MODULE.current_sha(catalog), blue)

    def test_rollback_plan_points_to_snapshot_release(self):
        with tempfile.TemporaryDirectory() as raw:
            catalog = Path(raw); blue, old = "b" * 40, "a" * 40
            (catalog / "releases" / blue).mkdir(parents=True); (catalog / "releases" / old).mkdir()
            (catalog / "current").symlink_to(catalog / "releases" / blue)
            (catalog / "node-config.json").write_text(json.dumps({"sourceSha": blue}))
            backup = catalog / "rollback" / f"{old}-before-{blue[:8]}"
            backup.mkdir(parents=True)
            (backup / "node-config.json").write_text(json.dumps({"sourceSha": old, "runtime": "rust-http"}))
            (catalog / "ci-receipts").mkdir()
            (catalog / "ci-receipts" / f"{blue}.rust.json").write_text(json.dumps({"state": "completed", "sha": blue, "backup": str(backup)}))
            args = MODULE.parser().parse_args(["--catalog", raw, "rollback"])
            plan = MODULE.rollback_plan(args)
            self.assertEqual(plan["blue"], blue); self.assertEqual(plan["rollbackTo"], old)

    def test_rollback_rejects_an_intervening_current_revision_before_using_receipt(self):
        with tempfile.TemporaryDirectory() as raw:
            catalog = Path(raw)
            blue, old, attempted = "c" * 40, "b" * 40, "a" * 40
            (catalog / "releases" / blue).mkdir(parents=True)
            (catalog / "releases" / old).mkdir()
            (catalog / "current").symlink_to(catalog / "releases" / blue)
            (catalog / "node-config.json").write_text(json.dumps({"sourceSha": blue}))
            backup = catalog / "rollback" / f"{old}-before-{blue[:8]}"
            backup.mkdir(parents=True)
            (backup / "node-config.json").write_text(json.dumps({"sourceSha": old, "runtime": "rust-http"}))
            (catalog / "ci-receipts").mkdir()
            (catalog / "ci-receipts" / f"{blue}.rust.json").write_text(
                json.dumps({"state": "completed", "sha": blue, "backup": str(backup)})
            )
            # The input supplied by the wrapper is the candidate it attempted,
            # even if a different release has since become current.
            args = MODULE.parser().parse_args(["--catalog", raw, "rollback"])
            args.expect_current = attempted
            with self.assertRaisesRegex(RuntimeError, "rollback_current_revision_changed"):
                MODULE.rollback_plan(args)
            self.assertEqual(MODULE.current_sha(catalog), blue)
            matching = MODULE.parser().parse_args(["--catalog", raw, "rollback", "--expect-current", blue])
            plan = MODULE.rollback_plan(matching)
            command = MODULE.promote_command(matching, plan["rollbackTo"], plan["blue"])
            self.assertEqual(command[command.index("--previous-sha") + 1], blue)
            # A stale config file must not defeat the fence when the live
            # selector changed, even if it still names the expected revision.
            (catalog / "current").unlink()
            (catalog / "current").symlink_to(catalog / "releases" / old)
            with self.assertRaisesRegex(RuntimeError, "rollback_current_revision_changed"):
                MODULE.rollback_plan(matching)
            self.assertEqual(MODULE.current_sha(catalog), old)

    def test_status_does_not_call_rollback_release_green(self):
        with tempfile.TemporaryDirectory() as raw:
            catalog = Path(raw); blue, old = "b" * 40, "a" * 40
            (catalog / "releases" / blue).mkdir(parents=True); (catalog / "releases" / old).mkdir()
            (catalog / "current").symlink_to(catalog / "releases" / blue)
            (catalog / "node-config.json").write_text(json.dumps({"sourceSha": blue}))
            backup = catalog / "rollback" / f"{old}-before-{blue[:8]}"
            backup.mkdir(parents=True)
            (backup / "node-config.json").write_text(json.dumps({"sourceSha": old, "runtime": "rust-http"}))
            (catalog / "ci-receipts").mkdir()
            (catalog / "ci-receipts" / f"{blue}.rust.json").write_text(json.dumps({"state": "completed", "sha": blue, "backup": str(backup)}))
            args = MODULE.parser().parse_args(["--catalog", raw, "status"])
            output = io.StringIO()
            with redirect_stdout(output): MODULE.status(args)
            value = json.loads(output.getvalue())
            self.assertIsNone(value["green"]["sha"])
            self.assertEqual(value["rollback"]["rollbackTo"], old)

    def test_stop_without_apply_is_plan_only(self):
        with tempfile.TemporaryDirectory() as raw:
            self.assertEqual(MODULE.main(["--state-dir", raw, "stop"]), 0)

    def test_documented_rollback_command_parses(self):
        doc = (ROOT / "docs/dev-release.md").read_text()
        arrays = re.findall(r'"rollback":\[(.*?)\]', doc, re.S)
        self.assertTrue(arrays)
        for entry in arrays:
            argv = [item.strip('" ') for item in entry.split(",")]
            MODULE.parser().parse_args(argv[2:])


if __name__ == "__main__": unittest.main()
