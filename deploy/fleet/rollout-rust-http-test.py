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
    def test_typescript_rollback_rejects_migrated_previous_shared_store(self):
        self.assert_typescript_store_restoration(shared=True)

    def test_typescript_rollback_checks_only_its_previous_store(self):
        self.assert_typescript_store_restoration(shared=False)

    def assert_typescript_store_restoration(self, *, shared):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            state = {key: root / key for key in ("config", "current", "dropin")}
            original = json.dumps({"sourceSha": old}).encode()
            state["config"].write_bytes(original)
            state["current"].symlink_to(root / old)
            profile = root / "profile.json"
            profile.write_text(json.dumps({"database": str(root / "owner.db")}))
            candidate_store = root / "owner.workflows.json"
            previous_store = root / "legacy" / "workflows.json"
            previous_store.parent.mkdir()
            legacy = b'[{"name":"example","source":"return 1;","updatedAt":"fixture"}]'
            upgraded = b'{"workflows":null,"herder_workflows_v2":{"workflows":[]}}'
            candidate_store.write_bytes(legacy)
            if shared:
                previous_store.symlink_to(candidate_store)
            else:
                previous_store.write_bytes(legacy)
            args = Namespace(fleet_dir=root, unit="herder.service", previous_sha=old, sha=new,
                             rollback=False, public_origin=None, port=18787, auth_config=None,
                             owner_profiles=[profile], web_root=root)
            starts = []

            def command(argv, **kwargs):
                if argv == ["systemctl", "--user", "daemon-reload"]:
                    return Mock(returncode=0)
                self.assertEqual(argv, ["systemctl", "--user", "start", args.unit])
                selected = json.loads(state["config"].read_text())["sourceSha"]
                starts.append(selected)
                if selected == new:
                    candidate_store.write_bytes(upgraded)
                else:
                    self.assertIsInstance(json.loads(previous_store.read_bytes()), list)
                return Mock(returncode=0)

            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(root / new, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "legacy_workflow_stores", return_value=([previous_store], (42, "fixture")), create=True),
                  patch.object(rollout, "quiesce_unit") as stop,
                  patch.object(rollout, "verify_external_workflow_writers"),
                  patch.object(rollout.subprocess, "run", side_effect=command),
                  patch.object(rollout, "active_generation", return_value=(42, "fixture")),
                  patch.object(rollout, "mcp_ready", side_effect=ValueError("candidate_readiness_failed")),
                  patch.object(rollout.time, "monotonic", return_value=1.0)):
                expected = "workflow_store_rollback_incompatible" if shared else "candidate_readiness_failed"
                with self.assertRaisesRegex(ValueError, expected):
                    rollout.apply(args, Mock(spec=rollout.ResourceLease))
                self.assertEqual(stop.call_count, 2)
            self.assertEqual(starts, [new] if shared else [new, old])
            self.assertEqual(candidate_store.read_bytes(), upgraded)
            if not shared:
                self.assertEqual(previous_store.read_bytes(), legacy)
                self.assertEqual(state["config"].read_bytes(), original)
                self.assertEqual(state["current"].readlink(), root / old)
                self.assertFalse(state["dropin"].exists())

    def test_partial_stop_readback_failure_restores_only_after_fresh_safe_proof(self):
        for outcome in ("inactive", "active", "readback_error", "populated"):
            with self.subTest(outcome=outcome):
                self.assert_partial_stop_recovery(outcome)

    def test_stop_error_restores_only_if_fresh_readback_proves_inactive(self):
        for outcome in ("inactive", "active"):
            with self.subTest(outcome=outcome):
                self.assert_partial_stop_recovery(outcome, stop_error=True)

    def assert_partial_stop_recovery(self, outcome, *, stop_error=False):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            state = {key: root / key for key in ("config", "current", "dropin")}
            original = json.dumps({"sourceSha": old}).encode()
            state["config"].write_bytes(original)
            state["current"].symlink_to(root / old)
            profile = root / "profile.json"
            profile.write_text(json.dumps({"database": str(root / "owner.db")}))
            cgroup = root / "cgroup"
            (cgroup / "herder.service").mkdir(parents=True)
            (cgroup / "cgroup.controllers").touch()
            (cgroup / "herder.service" / "cgroup.events").write_text(
                "populated 1\n" if outcome == "populated" else "populated 0\n")
            args = Namespace(fleet_dir=root, unit="herder.service", previous_sha=old, sha=new,
                             rollback=False, public_origin=None, port=18787, auth_config=None,
                             owner_profiles=[profile], web_root=root)
            active = "LoadState=loaded\nActiveState=active\nMainPID=42\nControlGroup=/herder.service\nTriggeredBy=\nInvocationID=fixture\n"
            inactive = "LoadState=loaded\nActiveState=inactive\nMainPID=0\nControlGroup=\nTriggeredBy=\n"
            shows, stops, starts = [], [], []

            def command(argv, **kwargs):
                if argv[:3] == ["systemctl", "--user", "show"]:
                    shows.append(argv)
                    if len(shows) == 1:
                        return Mock(stdout=active)
                    if (not stop_error and len(shows) == 2) or outcome == "readback_error":
                        raise rollout.subprocess.CalledProcessError(1, argv)
                    self.assertEqual(len(shows), 2 if stop_error else 3, "read-only recovery is bounded")
                    return Mock(stdout=active if outcome == "active" else inactive)
                if argv == ["systemctl", "--user", "stop", args.unit]:
                    stops.append(argv)
                    if stop_error:
                        raise rollout.subprocess.CalledProcessError(1, argv)
                    return Mock(returncode=0)
                if argv == ["systemctl", "--user", "daemon-reload"]:
                    return Mock(returncode=0)
                self.assertEqual(argv, ["systemctl", "--user", "start", args.unit])
                self.assertEqual(state["config"].read_bytes(), original)
                self.assertEqual(state["current"].readlink(), root / old)
                self.assertFalse(state["dropin"].exists())
                starts.append(old)
                return Mock(returncode=0)

            real_quiesce = rollout.quiesce_unit
            real_confirm = getattr(rollout, "confirm_unit_stopped", None)

            def confirm(unit, group, *_):
                self.assertIsNotNone(real_confirm)
                return real_confirm(unit, group, cgroup)

            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(root / new, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "legacy_workflow_stores", return_value=([root / "legacy" / "workflows.json"], (42, "fixture")), create=True),
                  patch.object(rollout, "quiesce_unit", side_effect=lambda unit, **kwargs: real_quiesce(unit, cgroup, **kwargs)),
                  patch.object(rollout, "confirm_unit_stopped", side_effect=confirm, create=True),
                  patch.object(rollout, "verify_external_workflow_writers"),
                  patch.object(rollout.subprocess, "run", side_effect=command)):
                with self.assertRaises((ValueError, rollout.subprocess.CalledProcessError)):
                    rollout.apply(args, Mock(spec=rollout.ResourceLease))
            self.assertEqual(len(stops), 1, "an ambiguous stop must never be repeated")
            self.assertEqual(len(shows), 2 if stop_error else 3, "recovery must obtain fresh process evidence")
            self.assertEqual(starts, [old] if outcome == "inactive" else [])
            self.assertEqual(state["config"].read_bytes(), original)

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
                  patch.object(rollout, "legacy_workflow_stores", return_value=([store], (42, "fixture")), create=True),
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
                  patch.object(rollout, "legacy_workflow_stores", return_value=([root / "legacy" / "workflows.json"], (42, "fixture")), create=True),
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
            previous_binary = root / old / "herder-http"
            state["config"].write_text(json.dumps({"sourceSha": old, "runtime": "rust-http",
                                                  "binary": str(previous_binary)}))
            previous_command = rollout.render_service_command(
                previous_binary, 18787, [profile], root, rollout.DEFAULT_PUBLIC_ORIGIN,
            )
            state["dropin"].write_bytes(previous_command)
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
            self.assertEqual(state["dropin"].read_bytes(), previous_command)

            events = []
            store = root / "owner.workflows.json"

            def systemctl(command, **_):
                if "--check-workflow-store" in command:
                    self.assertEqual(command, [str(previous_binary), "--check-workflow-store", str(store)])
                    return Mock(returncode=1)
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


    def test_unit_stop_decision_uses_observed_state(self):
        cases = [
            ("inactive", "0", "", "loaded", "", True, True),
            ("failed", "0", "", "loaded", "", True, True),
            ("active", "42", "/herder.service", "loaded", "", True, True),
            ("failed", "42", "/herder.service", "loaded", "", True, True),
            ("failed", "42", "", "loaded", "", True, False),
            ("active", "0", "", "loaded", "", True, False),
            ("failed", "0", "", "not-found", "", True, False),
            ("failed", "0", "", "loaded", "herder.socket", True, False),
            ("failed", "0", "", "loaded", "", False, False),
        ]
        for state, pid, group, loaded, triggered, cgroup_v2, expected in cases:
            with self.subTest(state=state, pid=pid, group=group, loaded=loaded,
                              triggered=triggered, cgroup_v2=cgroup_v2):
                fields = {"ActiveState": state, "MainPID": pid, "ControlGroup": group,
                          "LoadState": loaded, "TriggeredBy": triggered}
                self.assertEqual(rollout.unit_may_be_stopped(fields, cgroup_v2), expected)

    def test_failed_unit_without_cgroup_requires_inactive_readback(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "cgroup.controllers").touch()
            failed = "LoadState=loaded\nActiveState=failed\nMainPID=0\nControlGroup=\nTriggeredBy=\n"
            for state, pid, allowed in [("inactive", "0", True),
                                        ("failed", "0", False),
                                        ("inactive", "42", False)]:
                with self.subTest(state=state, pid=pid):
                    after = f"LoadState=loaded\nActiveState={state}\nMainPID={pid}\nControlGroup=\nTriggeredBy=\n"
                    with patch.object(rollout.subprocess, "run", side_effect=[
                        Mock(stdout=failed), Mock(), Mock(stdout=after),
                    ]) as systemctl:
                        if allowed:
                            rollout.quiesce_unit("herder.service", root)
                        else:
                            with self.assertRaisesRegex(ValueError, "workflow_writers_not_quiescent"):
                                rollout.quiesce_unit("herder.service", root)
                        self.assertEqual(systemctl.call_count, 3)
                        self.assertEqual(systemctl.call_args_list[1].args[0],
                                         ["systemctl", "--user", "stop", "herder.service"])

    def test_failed_candidate_profile_does_not_block_restoring_distinct_profile(self):
        self.assert_distinct_profile_restoration(manual=False)

    def test_manual_rollback_checks_only_its_selected_profile(self):
        self.assert_distinct_profile_restoration(manual=True)

    def assert_distinct_profile_restoration(self, *, manual):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            releases = {old: root / old, new: root / new}
            binaries = {sha: release / "herder-http" for sha, release in releases.items()}
            profiles = {sha: root / f"{sha[:1]}.json" for sha in releases}
            stores = {sha: root / f"{sha[:1]}.workflows.json" for sha in releases}
            legacy = b'{"workflows":[]}'
            upgraded = b'{"workflows":null,"herder_workflows_v2":{"workflows":[]}}'
            for sha, profile in profiles.items():
                profile.write_text(json.dumps({"database": str(root / f"{sha[:1]}.db")}))
                stores[sha].write_bytes(upgraded if manual and sha == new else legacy)
            commands = {
                sha: rollout.render_service_command(binary, 18787, [profiles[sha]], root,
                                                    rollout.DEFAULT_PUBLIC_ORIGIN)
                for sha, binary in binaries.items()
            }
            configs = {
                sha: json.dumps({"sourceSha": sha, "runtime": "rust-http",
                                 "binary": str(binaries[sha]), "unit": "herder.service",
                                 "port": 18787}).encode()
                for sha in releases
            }
            current, target = (new, old) if manual else (old, new)
            state = {key: root / key for key in ("config", "current", "dropin")}
            state["config"].write_bytes(configs[current])
            state["dropin"].write_bytes(commands[current])
            state["current"].symlink_to(releases[current])
            args = Namespace(fleet_dir=root, unit="herder.service", previous_sha=current, sha=target,
                             rollback=manual, public_origin=None, port=18787, auth_config=None,
                             owner_profiles=[profiles[target]], web_root=root)
            probes, started = [], []

            def command(argv, **kwargs):
                if "--check-workflow-store" in argv:
                    pair = (Path(argv[0]), Path(argv[2]))
                    probes.append(pair)
                    # The older binary is incompatible only with the distinct B store.
                    return Mock(returncode=int(pair == (binaries[old], stores[new])))
                if argv == ["systemctl", "--user", "daemon-reload"]:
                    return Mock(returncode=0)
                self.assertEqual(argv, ["systemctl", "--user", "start", args.unit])
                sha = json.loads(state["config"].read_text())["sourceSha"]
                if not manual and sha == new:
                    stores[new].write_bytes(upgraded)
                    raise rollout.subprocess.CalledProcessError(1, argv)
                started.append(sha)
                return Mock(returncode=0)

            lease = Mock(
                spec=rollout.ResourceLease,
                client_sha="c" * 40,
                bridge=str(root / "fixture-lease-client"),
                digest="d" * 64,
            )
            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(releases[target], {"binary_sha256": "fixture"})),
                  patch.object(rollout, "restoration_snapshot",
                               return_value=(configs[target], commands[target], 18787, rollout.DEFAULT_PUBLIC_ORIGIN)),
                  patch.object(rollout, "quiesce_unit") as quiesce,
                  patch.object(rollout, "verify_external_workflow_writers") as writers,
                  patch.object(rollout.subprocess, "run", side_effect=command),
                  patch.object(rollout, "active_generation", return_value=(42, "fixture-generation")),
                  patch.object(rollout, "mcp_ready", return_value=True),
                  patch.object(rollout.time, "monotonic", return_value=1.0)):
                if manual:
                    result = rollout.apply(args, lease)
                    self.assertEqual((result["state"], result["sha"]), ("completed", old))
                else:
                    with self.assertRaises(rollout.subprocess.CalledProcessError):
                        rollout.apply(args, lease)
                self.assertEqual(set(quiesce.call_args_list[0].kwargs["stores"]), set(stores.values()))
                self.assertGreater(len(writers.call_args_list), 0)
                for call in writers.call_args_list:
                    self.assertEqual(set(call.args[0]), set(stores.values()))
            self.assertEqual(started, [old])
            self.assertEqual(state["config"].read_bytes(), configs[old])
            self.assertEqual(state["dropin"].read_bytes(), commands[old])
            self.assertEqual(state["current"].readlink(), releases[old])
            self.assertEqual(stores[old].read_bytes(), legacy)
            self.assertEqual(stores[new].read_bytes(), upgraded)
            self.assertNotIn((binaries[old], stores[new]), probes)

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

    def test_unreadable_process_environ_does_not_block_cutover(self):
        # Same-uid processes with dumpable=0 (e.g. sd-pam) deny environ reads;
        # they are not evidence of a workflow writer and must not block promote.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            store = root / "workflows.json"
            store.write_text("{}\n")
            opaque = root / "10584"
            opaque.mkdir()
            (opaque / "environ").write_bytes(b"")
            (opaque / "environ").chmod(0)
            writer = root / "43"
            writer.mkdir()
            (writer / "environ").write_bytes(os.fsencode(f"AGENT_HERDER_WORKFLOW_STATE={root}\0"))
            with self.assertRaisesRegex(ValueError, "workflow_writers_not_quiescent"):
                rollout.verify_external_workflow_writers([store], root)
            (writer / "environ").chmod(0o644)
            (writer / "environ").write_bytes(b"")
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
            stopped = "LoadState=loaded\nActiveState=inactive\nMainPID=0\nControlGroup=\nTriggeredBy=\n"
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
            stopped = "LoadState=loaded\nActiveState=inactive\nMainPID=0\nControlGroup=\nTriggeredBy=\n"
            with patch.object(rollout.subprocess, "run", side_effect=[
                Mock(stdout=active), Mock(), Mock(stdout=stopped),
            ]) as systemctl:
                rollout.quiesce_unit("herder.service", root)
                self.assertEqual(systemctl.call_args_list[1].args[0],
                                 ["systemctl", "--user", "stop", "herder.service"])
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
