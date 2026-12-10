import importlib.util
from argparse import Namespace
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch
ROOT = Path(__file__).resolve().parents[2]
def load(name, path):
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module
rollout = load("rollout_rust_http", "deploy/fleet/rollout-rust-http.py")
builder = load("build_rust_http", "deploy/fleet/build-rust-http.py")
class CatalogSelection(unittest.TestCase):
    def test_legacy_store_survives_failed_daemon_reload(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            state = {key: root / key for key in ("config", "current", "dropin")}
            original = json.dumps({"sourceSha": old}).encode()
            state["config"].write_bytes(original)
            state["current"].symlink_to(root / old)
            profile = root / "profile.json"
            profile.write_text(json.dumps({"database": str(root / "owner.db")}))
            store = root / "owner.workflows.json"
            legacy = b'[{"name":"example","source":"return 1;","updatedAt":"2026-12-10T00:00:00.000Z"}]'
            store.write_bytes(legacy)
            args = Namespace(fleet_dir=root, unit="herder.service", previous_sha=old, sha=new,
                             rollback=False, public_origin=None, port=18787, auth_config=None,
                             owner_profiles=[profile], web_root=root)
            reload = [0]
            started = []

            def command(argv, **kwargs):
                if argv[-1] == "daemon-reload":
                    reload[0] += 1
                    if reload[0] == 1:
                        raise rollout.subprocess.CalledProcessError(1, argv)
                if argv[-2:] == ["start", args.unit]:
                    started.append(state["config"].read_bytes())
                return Mock(returncode=0)

            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(root / new, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "quiesce_unit"),
                  patch.object(rollout, "verify_external_workflow_writers"),
                  patch.object(rollout.subprocess, "run", side_effect=command)):
                with self.assertRaises(rollout.subprocess.CalledProcessError):
                    rollout.apply(args, Mock(spec=rollout.ResourceLease))
            self.assertEqual(started, [original])
            self.assertEqual(state["current"].readlink(), root / old)
            self.assertFalse(state["dropin"].exists())
            self.assertEqual(store.read_bytes(), legacy)

    def test_writer_verification_failure_restarts_unchanged_previous_service(self):
        self.assert_writer_failure_recovery(fail_at=1)

    def test_writer_verification_failure_after_switch_restores_previous_service(self):
        self.assert_writer_failure_recovery(fail_at=2)

    def assert_writer_failure_recovery(self, fail_at):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            release = root / new
            profile = root / "profile.json"
            profile.write_text(json.dumps({"database": str(root / "owner.db")}))
            state = {key: root / key for key in ("config", "current", "dropin")}
            old_config = json.dumps({"sourceSha": old}).encode()
            state["config"].write_bytes(old_config)
            state["dropin"].write_bytes(b"previous service configuration")
            state["current"].symlink_to(root / old)
            args = Namespace(fleet_dir=root, unit="herder.service", previous_sha=old, sha=new,
                             rollback=False, public_origin=None, port=18787, auth_config=None,
                             owner_profiles=[profile], web_root=root)
            events = []
            checks = []

            def verify(_):
                checks.append(True)
                if len(checks) >= fail_at:
                    raise ValueError("workflow_writers_not_quiescent")

            def command(argv, **kwargs):
                if argv[0] == "git":
                    return Mock(returncode=0)
                if argv[-1] == "daemon-reload":
                    return Mock(returncode=0)
                self.assertEqual(argv, ["systemctl", "--user", "start", args.unit])
                self.assertEqual(state["config"].read_bytes(), old_config)
                self.assertEqual(state["dropin"].read_bytes(), b"previous service configuration")
                self.assertEqual(os.readlink(state["current"]), str(root / old))
                events.append("previous started")
                return Mock(returncode=0)

            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(release, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "quiesce_unit", side_effect=lambda _, **kwargs: events.append("stopped")),
                  patch.object(rollout, "verify_external_workflow_writers", side_effect=verify),
                  patch.object(rollout.subprocess, "run", side_effect=command)):
                with self.assertRaisesRegex(ValueError, "workflow_writers_not_quiescent"):
                    rollout.apply(args, Mock(spec=rollout.ResourceLease))
            self.assertEqual(events, ["stopped", "previous started"])
            self.assertEqual(len(checks), fail_at)

    def test_apply_refuses_to_switch_or_start_when_quiescence_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            release = root / new
            profile = root / "profile.json"
            profile.write_text(json.dumps({"database": str(root / "owner.db")}))
            state = {key: root / key for key in ("config", "current", "dropin")}
            state["config"].write_text(json.dumps({"sourceSha": old}))
            args = Namespace(fleet_dir=root, unit="herder.service", previous_sha=old, sha=new,
                             rollback=False, public_origin=None, port=18787, auth_config=None,
                             owner_profiles=[profile], web_root=root)
            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(release, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "quiesce_unit", side_effect=ValueError("workflow_writers_not_quiescent")),
                  patch.object(rollout.subprocess, "run", return_value=Mock(returncode=0)) as commands):
                with self.assertRaisesRegex(ValueError, "workflow_writers_not_quiescent"):
                    rollout.apply(args, Mock(spec=rollout.ResourceLease))
                commands.assert_not_called()
            self.assertEqual(json.loads(state["config"].read_text())["sourceSha"], old)
            self.assertFalse(state["current"].exists())
            self.assertFalse(state["dropin"].exists())

            events = []
            store = root / "owner.workflows.json"

            def systemctl(command, **_):
                if command[-1] == "daemon-reload":
                    return Mock(returncode=0)
                self.assertEqual(command, ["systemctl", "--user", "start", args.unit])
                self.assertEqual(events, ["quiesced"])
                events.append("candidate started")
                store.write_text('{"workflows":null,"herder_workflows_v2":{"workflows":[]}}')
                raise rollout.subprocess.CalledProcessError(1, command)

            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(release, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "quiesce_unit", side_effect=lambda _, **kwargs: events.append("quiesced")),
                  patch.object(rollout, "verify_external_workflow_writers"),
                  patch.object(rollout.subprocess, "run", side_effect=systemctl)):
                with self.assertRaisesRegex(ValueError, "workflow_store_rollback_incompatible"):
                    rollout.apply(args, Mock(spec=rollout.ResourceLease))
            self.assertEqual(events, ["quiesced", "candidate started", "quiesced"])
            self.assertEqual(json.loads(state["config"].read_text())["sourceSha"], new)

    def test_external_legacy_writer_using_store_alias_prevents_cutover(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            store = root / "owner.workflows.json"
            (root / "workflows.json").symlink_to(store)
            process = root / "1234"
            process.mkdir()
            (process / "environ").write_bytes(os.fsencode(f"AGENT_HERDER_WORKFLOW_STATE={root}\0"))
            with self.assertRaisesRegex(ValueError, "workflow_writers_not_quiescent"):
                rollout.verify_external_workflow_writers([store], root)

    def test_external_writer_conflict_is_detected_before_stop(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "cgroup.controllers").touch()
            active = "LoadState=loaded\nActiveState=active\nMainPID=42\nControlGroup=/herder.service\nTriggeredBy=\n"
            store = root / "workflows.json"
            for pid, group in [(42, "/herder.service"), (43, "/legacy.service")]:
                process = root / str(pid)
                process.mkdir()
                (process / "cgroup").write_text(f"0::{group}\n")
                (process / "environ").write_bytes(os.fsencode(f"AGENT_HERDER_WORKFLOW_STATE={root}\0"))
            with patch.object(rollout.subprocess, "run", return_value=Mock(stdout=active)) as systemctl:
                with self.assertRaisesRegex(ValueError, "workflow_writers_not_quiescent"):
                    rollout.quiesce_unit("herder.service", root, stores=(store,), proc=root)
                self.assertEqual(systemctl.call_count, 1)
            (root / "43" / "environ").write_bytes(b"")
            stopped = "LoadState=loaded\nActiveState=inactive\nMainPID=0\nControlGroup=\n"
            with patch.object(rollout.subprocess, "run", side_effect=[Mock(stdout=active), Mock(), Mock(stdout=stopped)]) as systemctl:
                rollout.quiesce_unit("herder.service", root, stores=(store,), proc=root)
                self.assertEqual(systemctl.call_args_list[1].args[0][-2:], ["stop", "herder.service"])
            with self.assertRaisesRegex(ValueError, "workflow_writers_not_quiescent"):
                rollout.verify_external_workflow_writers([store], root)

    def test_stop_is_followed_by_positive_cgroup_readback(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "cgroup.controllers").touch()
            group = root / "herder.service"
            group.mkdir()
            events = group / "cgroup.events"
            events.write_text("populated 0\nfrozen 0\n")
            active = "LoadState=loaded\nActiveState=active\nMainPID=42\nControlGroup=/herder.service\nTriggeredBy=\n"
            stopped = "LoadState=loaded\nActiveState=inactive\nMainPID=0\nControlGroup=\n"
            with patch.object(rollout.subprocess, "run", side_effect=[
                Mock(stdout=active), Mock(), Mock(stdout=stopped),
            ]) as systemctl:
                rollout.quiesce_unit("herder.service", root)
                self.assertEqual(systemctl.call_args_list[1].args[0],
                                 ["systemctl", "--user", "stop", "herder.service"])
            failed = stopped.replace("ActiveState=inactive", "ActiveState=failed") + "TriggeredBy=\n"
            with patch.object(rollout.subprocess, "run", side_effect=[
                Mock(stdout=failed), Mock(), Mock(stdout=stopped),
            ]) as systemctl:
                rollout.quiesce_unit("herder.service", root)
                self.assertEqual(systemctl.call_count, 3)
            events.write_text("populated 1\nfrozen 0\n")
            with patch.object(rollout.subprocess, "run", side_effect=[
                Mock(stdout=active), Mock(), Mock(stdout=stopped),
            ]):
                with self.assertRaisesRegex(ValueError, "workflow_writers_not_quiescent"):
                    rollout.quiesce_unit("herder.service", root)
            with patch.object(rollout.subprocess, "run", side_effect=[
                Mock(stdout=active), Mock(), rollout.subprocess.CalledProcessError(1, ["systemctl", "show"]),
            ]) as systemctl:
                with self.assertRaises(rollout.subprocess.CalledProcessError):
                    rollout.quiesce_unit("herder.service", root)
                self.assertEqual(systemctl.call_count, 3)

    def test_rollback_checks_target_support_for_upgraded_workflow_store(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            profile = root / "profile.json"
            profile.write_text(f'{{"database":"{root / "owner.db"}"}}')
            binary = root / "herder-http"
            command = rollout.render_service_command(binary, 18787, [profile], root, rollout.DEFAULT_PUBLIC_ORIGIN)
            store = root / "owner.workflows.json"
            store.write_text('{"workflows":[]}')
            with patch.object(rollout.subprocess, "run") as probe:
                stores = rollout.workflow_stores(command, binary)
                rollout.check_rollback_workflows(stores, binary)
                probe.assert_not_called()
                with self.assertRaisesRegex(ValueError, "workflow_store_rollback_incompatible"):
                    rollout.check_rollback_workflows(stores, None)
                store.write_text('{"workflows":null,"herder_workflows_v2":{"workflows":[]}}')
                probe.return_value.returncode = 1
                with self.assertRaisesRegex(ValueError, "workflow_store_rollback_incompatible"):
                    rollout.check_rollback_workflows(stores, binary)
                with self.assertRaisesRegex(ValueError, "workflow_store_rollback_incompatible"):
                    rollout.check_rollback_workflows(stores, None)
                probe.return_value.returncode = 0
                rollout.check_rollback_workflows(stores, binary)
                self.assertEqual(probe.call_args.args[0], [str(binary), "--check-workflow-store", str(store)])

    def test_target_catalogs(self):
        self.assertEqual(rollout.catalog_tools("flat"), {"discover_instances", "session_list"})
        self.assertEqual(rollout.catalog_tools("legacy"), {"discover", "sessions"})
    def test_new_manifest_records_flat(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "herder-http"
            binary.write_bytes(b"fixture")
            binary.chmod(0o500)
            manifest = builder.build_candidate(binary, root / "fleet", "a" * 40, 18787)
            self.assertEqual(manifest["catalog"], "flat")
if __name__ == "__main__":
    unittest.main()
