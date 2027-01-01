import importlib.util
import fcntl
import io
from argparse import Namespace
import json
import os
import socket
from pathlib import Path
import subprocess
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
compiler_bundle = load("workflow_compiler", "deploy/fleet/workflow_compiler.py")
def promotion_args(root, old, new, *, rollback=False, profile=None):
    return Namespace(fleet_dir=root, unit="herder.service", previous_sha=old, sha=new,
                     rollback=rollback, public_origin=None, port=18787, auth_config=None,
                     owner_profiles=[profile] if profile else None, web_root=root)
class SettleClock:
    """A stop that never settles must end in a refusal at once, not after four real minutes."""
    def setUp(self):
        now = [0.0]
        patcher = patch.dict(rollout.CHECK["SETTLE_CLOCK"], {"sleep": lambda seconds: now.__setitem__(0, now[0] + seconds),
                                                            "now": lambda: now[0]})
        patcher.start()
        self.addCleanup(patcher.stop)
        super().setUp()
class ApplyPromotion(SettleClock, unittest.TestCase):
    def test_wrapper_forwards_prompt_before_reading_answer(self):
        dev = load("dev_release", "deploy/fleet/dev-release.py")
        with tempfile.TemporaryDirectory() as directory, patch.object(dev.sys, "stdout", io.StringIO()) as output:
            with patch.object(dev.subprocess, "run", return_value=Mock(returncode=3, stdout='', stderr=None)) as run:
                self.assertEqual(dev.run_command(['rollout'], 'rollback', Path(directory), True), 3)
            self.assertFalse(run.call_args.kwargs.get('capture_output'))
            self.assertIsNone(run.call_args.kwargs.get('stderr'))
            self.assertEqual(json.loads(output.getvalue())['state'], 'input_required')

    def test_unconfirmed_stop_never_silently_restores_or_repeats(self):
        for answer in ("", "no\n"):
            with self.subTest(answer=answer), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                args = promotion_args(root, "a" * 40, "b" * 40)
                state = {key: root / key for key in ("config", "current", "dropin")}
                original = json.dumps({"sourceSha": args.previous_sha}).encode()
                state["config"].write_bytes(original)
                def uncertain(unit, **kwargs):
                    kwargs["on_stop"]("/herder.service")
                    raise ValueError("unit_not_stoppable")
                diagnostic = io.StringIO()
                with (patch.object(rollout, "paths", return_value=state),
                      patch.object(rollout, "candidate", return_value=(root / args.sha, {"binary_sha256": "fixture"})),
                      patch.object(rollout, "quiesce_unit", side_effect=uncertain) as stop,
                      patch.object(rollout, "confirm_unit_stopped") as proof,
                      patch.object(rollout.sys, "stdin", io.StringIO(answer)),
                      patch.object(rollout.sys, "stderr", diagnostic),
                      patch.object(rollout.subprocess, "run") as cmd):
                    with self.assertRaises(rollout.StopDecision):
                        rollout.apply(args, Mock())
                question = json.loads(diagnostic.getvalue())
                self.assertEqual(question["state"], "input_required")
                self.assertIn(args.unit, question["human_request"]["question"])
                self.assertIn("unit_not_stoppable", question["reason"])
                stop.assert_called_once()
                proof.assert_not_called()
                # Nobody answered: what ran before is started again. An explicit no is kept.
                self.assertEqual([call.args[0] for call in cmd.call_args_list],
                                 [] if answer else [["systemctl", "--user", "start", args.unit]])
                self.assertEqual(state["config"].read_bytes(), original)

    def test_apply_switches_writes_receipt_and_reports_readiness(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            release = root / new
            state = {key: root / key for key in ("config", "current", "dropin")}
            state["config"].write_bytes(json.dumps({"sourceSha": old}).encode())
            args = promotion_args(root, old, new)
            with socket.socket() as probe:
                probe.bind(("127.0.0.1", 0))
                args.port = probe.getsockname()[1]
            (root / "cgroup.controllers").touch()
            (root / "herder.service").mkdir()
            (root / "herder.service/cgroup.events").write_text("populated 0\n")
            statuses = iter(["ActiveState=active\nMainPID=42", "ActiveState=failed\nMainPID=0\nResult=timeout",
                             "ActiveState=inactive\nMainPID=0"])
            real_quiesce = rollout.quiesce_unit
            clock = iter([1.0, 1.1, 1.2, 1.3])
            def command(argv, **kwargs):
                if argv[2] == "show":
                    self.assertIn("Result", argv)
                    return Mock(stdout=f"LoadState=loaded\nControlGroup=/herder.service\nTriggeredBy=\n{next(statuses)}\n")
                if argv[2] in ("stop", "reset-failed"):
                    return Mock(returncode=0)
                if argv[-1] == "daemon-reload":
                    return Mock(returncode=0)
                self.assertEqual(argv, ["systemctl", "--user", "start", args.unit])
                self.assertEqual(json.loads(state["config"].read_text())["sourceSha"], new)
                self.assertEqual(state["current"].readlink(), release)
                self.assertIn(f"[Service]", state["dropin"].read_text())
                return Mock(returncode=0)
            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(release, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "quiesce_unit", side_effect=lambda unit, **kw: real_quiesce(unit, root, **kw)) as quiesce,
                  patch.object(rollout.subprocess, "run", side_effect=command),
                  patch.object(rollout, "active_generation", return_value=(42, "fixture-generation")),
                  patch.object(rollout, "mcp_ready", return_value=True) as ready,
                  patch.object(rollout.time, "monotonic",
                               side_effect=lambda: next(clock))):
                result = rollout.apply(args, Mock())
            self.assertEqual((result["state"], result["sha"], result["mcpReady"]),
                             ("completed", new, True))
            self.assertEqual(result["pid"], 42)
            self.assertEqual(ready.call_args.args[1], rollout.DEFAULT_PUBLIC_ORIGIN)
            receipt = json.loads((root / "ci-receipts" / f"{new}.rust.json").read_text())
            self.assertEqual(receipt["state"], "completed")
            self.assertIn("backup", receipt)
            self.assertEqual(quiesce.call_count, 1)
            self.assertTrue(state["current"].readlink() == release)
    def test_apply_refuses_to_switch_or_start_when_quiescence_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            release = root / new
            state = {key: root / key for key in ("config", "current", "dropin")}
            previous_binary = root / old / "herder-http"
            state["config"].write_text(json.dumps({"sourceSha": old, "runtime": "rust-http",
                                                   "binary": str(previous_binary)}))
            previous_command = rollout.render_service_command(
                previous_binary, 18787, [root / 'versioned-profile'], root, rollout.DEFAULT_PUBLIC_ORIGIN,
            )
            state["dropin"].write_bytes(previous_command)
            args = promotion_args(root, old, new)
            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(release, {"binary_sha256": "fixture"})),
                  patch.object(rollout, 'render_service_command', wraps=rollout.render_service_command) as render,
                  patch.object(rollout, "quiesce_unit", side_effect=ValueError("unit_not_stoppable")),
                  patch.object(rollout.sys, "stdin", io.StringIO("no\n")),
                  patch.object(rollout.sys, "stderr", io.StringIO()),
                  patch.object(rollout.subprocess, "run", return_value=Mock(returncode=0)) as commands):
                with self.assertRaisesRegex(ValueError, "unit_not_stoppable"):
                    rollout.apply(args, Mock())
                commands.assert_not_called()
                self.assertEqual(list(map(str, render.call_args.args[2])), [str(root / 'versioned-profile')])
            self.assertEqual(json.loads(state["config"].read_text())["sourceSha"], old)
            self.assertFalse(state["current"].exists())
            self.assertEqual(state["dropin"].read_bytes(), previous_command)
    def test_a_stop_that_is_not_confirmed_starts_the_previous_version_again(self):
        """01.01: the unit was stopped, the confirmation failed, nobody answered the question,
        and herder stayed down until somebody started it by hand."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            state = {key: root / key for key in ("config", "current", "dropin")}
            original = json.dumps({"sourceSha": old}).encode()
            state["config"].write_bytes(original)
            state["dropin"].write_bytes(b"previous service configuration")
            state["current"].symlink_to(root / old)
            args = promotion_args(root, old, new)

            def stop(unit, *, on_stop, **kwargs):
                on_stop("/herder.service")
                raise ValueError("unit_not_stoppable")

            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(root / new, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "quiesce_unit", side_effect=stop),
                  patch.object(rollout, "confirm_unit_stopped", side_effect=ValueError("unit_not_stoppable")),
                  patch.object(rollout.sys, "stdin", io.StringIO("")),
                  patch.object(rollout.sys, "stderr", io.StringIO()),
                  patch.object(rollout.subprocess, "run", return_value=Mock(returncode=0)) as commands):
                with self.assertRaisesRegex(ValueError, "unit_not_stoppable"):
                    rollout.apply(args, Mock())
            self.assertEqual([call.args[0] for call in commands.call_args_list],
                             [["systemctl", "--user", "start", args.unit]])
            self.assertEqual(state["config"].read_bytes(), original)
            self.assertEqual(state["dropin"].read_bytes(), b"previous service configuration")
    def test_what_ran_is_started_only_when_nothing_changed_and_nobody_said_no(self):
        for recovery, cancelled, unchanged, starts in [
            ("confirm_previous_stop", False, True, True), ("confirm_previous_stop", True, True, False),
            ("confirm_previous_stop", False, False, False), ("stop_candidate", False, True, False),
        ]:
            with self.subTest(recovery=recovery, cancelled=cancelled, unchanged=unchanged):
                self.assertEqual(rollout.starts_what_ran(recovery, cancelled, unchanged), starts)
    def test_daemon_reload_failure_restores_previous_service(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            release = root / new
            state = {key: root / key for key in ("config", "current", "dropin")}
            original = json.dumps({"sourceSha": old}).encode()
            state["config"].write_bytes(original)
            state["dropin"].write_bytes(b"previous service configuration")
            state["current"].symlink_to(root / old)
            args = promotion_args(root, old, new)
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
                  patch.object(rollout, "candidate", return_value=(release, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "quiesce_unit"),
                  patch.object(rollout, "confirm_unit_stopped") as confirm,
                  patch.object(rollout.subprocess, "run", side_effect=command)):
                with self.assertRaises(rollout.subprocess.CalledProcessError):
                    rollout.apply(args, Mock())
            confirm.assert_called_once()
            self.assertEqual(started, [original])
            self.assertEqual(state["current"].readlink(), root / old)
            self.assertEqual(state["dropin"].read_bytes(), b"previous service configuration")
            self.assertEqual(state["config"].read_bytes(), original)
    def test_readback_timeout_stops_candidate_and_restores_previous(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            release = root / new
            state = {key: root / key for key in ("config", "current", "dropin")}
            original = json.dumps({"sourceSha": old, "webPort": 19999}).encode()
            state["config"].write_bytes(original)
            state["dropin"].write_bytes(b"previous service configuration")
            state["current"].symlink_to(root / old)
            args = promotion_args(root, old, new)
            clock = iter([1.0] + [3.0] * 4 + [91.0])
            events = []
            quiesce_calls = [0]
            def command(argv, **kwargs):
                if argv[-1] == "daemon-reload":
                    return Mock(returncode=0)
                self.assertEqual(argv, ["systemctl", "--user", "start", args.unit])
                events.append("started " + json.loads(state["config"].read_text())["sourceSha"][:1])
                return Mock(returncode=0)
            def quiesce(unit, **kwargs):
                quiesce_calls[0] += 1
                if quiesce_calls[0] == 2:
                    self.assertEqual(kwargs["ports"], (19999,))
                events.append("quiesced")
            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(release, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "quiesce_unit", side_effect=quiesce),
                  patch.object(rollout.subprocess, "run", side_effect=command),
                  patch.object(rollout, "active_generation", return_value=None),
                  patch.object(rollout, "mcp_ready", return_value=False),
                  patch.object(rollout.time, "monotonic", side_effect=lambda: next(clock))):
                with self.assertRaisesRegex(ValueError, "rust_runtime_readback_timeout"):
                    rollout.apply(args, Mock())
            self.assertEqual(events, ["quiesced", "started b", "quiesced", "started a"])
            self.assertEqual(quiesce_calls[0], 2)
            self.assertEqual(state["config"].read_bytes(), original)
            self.assertEqual(state["dropin"].read_bytes(), b"previous service configuration")
            self.assertEqual(state["current"].readlink(), root / old)
    def test_wrong_runner_after_ready_restores_original_profile_selection(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = 'a' * 40, 'b' * 40
            args = promotion_args(root, old, new)
            args.chatgpt_runner = ['runner', 'old', 'new']
            state = {key: root / key for key in ('config', 'current', 'dropin')}
            binary = root / old / 'herder-http'
            state['current'].symlink_to(root / old)
            original = rollout.render_service_command(binary, 18787, [root / 'old-profile'], root,
                                                      rollout.DEFAULT_PUBLIC_ORIGIN)
            state['dropin'].write_bytes(original)
            state['config'].write_text(json.dumps({'sourceSha': old, 'runtime': 'rust-http', 'binary': str(binary)}))
            starts = []
            def command(argv, **kwargs):
                if 'start' in argv:
                    starts.append(state['dropin'].read_bytes())
            with (patch.object(rollout, 'paths', return_value=state),
                  patch.object(rollout, 'candidate', side_effect=lambda c, sha: (root / sha, {'binary_sha256': 'fixture'})),
                  patch.object(rollout, 'active_generation', return_value=(42, 'live')),
                  patch.object(rollout.runners, 'prepare', return_value=([root / 'new-profile'], {'chatgpt-maha': ('new', 'new')}, None)),
                  patch.object(rollout.runners, 'children', return_value=[('chatgpt-maha', 43, 'new', 'old')]),
                  patch.object(rollout, 'quiesce_unit'), patch.object(rollout, 'mcp_ready', return_value=True),
                  patch.object(rollout.subprocess, 'run', side_effect=command)):
                with self.assertRaisesRegex(ValueError, 'unexpected or duplicate runner'):
                    rollout.apply(args, Mock())
            self.assertIn(b'new-profile', starts[0])
            self.assertEqual(starts[1:], [original])
            self.assertEqual(state['current'].readlink(), root / old)

    def test_manual_rollback_restores_recorded_release(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            releases = {old: root / old, new: root / new}
            binaries = {sha: release / "herder-http" for sha, release in releases.items()}
            ports = {old: 18787, new: 19999}
            profile = root / "c.json"
            profile.write_text(json.dumps({"database": str(root / "owner.db")}))
            commands = {
                sha: rollout.render_service_command(binaries[sha], ports[sha], [profile], root,
                                                    rollout.DEFAULT_PUBLIC_ORIGIN)
                for sha in releases
            }
            configs = {
                sha: json.dumps({"sourceSha": sha, "runtime": "rust-http",
                                 "binary": str(binaries[sha]), "unit": "herder.service",
                                 "port": ports[sha]}).encode()
                for sha in releases
            }
            state = {key: root / key for key in ("config", "current", "dropin")}
            state["config"].write_bytes(configs[new])
            state["dropin"].write_bytes(commands[new])
            state["current"].symlink_to(releases[new])
            args = promotion_args(root, new, old, rollback=True, profile=profile)
            clock = iter([1.0, 1.1, 1.2, 1.3])
            started = []
            def command(argv, **kwargs):
                if argv == ["systemctl", "--user", "daemon-reload"]:
                    return Mock(returncode=0)
                self.assertEqual(argv, ["systemctl", "--user", "start", args.unit])
                started.append(json.loads(state["config"].read_text())["sourceSha"])
                return Mock(returncode=0)
            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(releases[old], {"binary_sha256": "fixture"})),
                  patch.object(rollout, "restoration_snapshot",
                               return_value=(configs[old], commands[old], 18787, rollout.DEFAULT_PUBLIC_ORIGIN)),
                  patch.object(rollout, "quiesce_unit") as stop,
                  patch.object(rollout.subprocess, "run", side_effect=command),
                  patch.object(rollout, "active_generation", return_value=(42, "fixture-generation")),
                  patch.object(rollout, "mcp_ready", return_value=True),
                   patch.object(rollout.time, "monotonic", side_effect=lambda: next(clock))):
                result = rollout.apply(args, Mock())
            self.assertEqual((result["state"], result["sha"]), ("completed", old))
            self.assertEqual(stop.call_args.kwargs["ports"], (18787,))
            self.assertEqual(started, [old])
            self.assertEqual(state["config"].read_bytes(), configs[old])
            self.assertEqual(state["dropin"].read_bytes(), commands[old])
            self.assertEqual(state["current"].readlink(), releases[old])
    def test_partial_stop_readback_failure_restores_only_after_fresh_safe_proof(self):
        for outcome in ("inactive", "active", "readback_error", "legacy_busy_candidate"):
            with self.subTest(outcome=outcome):
                self.assert_partial_stop_recovery(outcome)
    def test_stop_error_restores_only_after_verified_quiescence(self):
        for outcome in ("inactive", "active", "timeout", "busy", "changed", "populated", "failed", "live_pid"):
            with self.subTest(outcome=outcome):
                self.assert_partial_stop_recovery(outcome, stop_error=True)
    def assert_partial_stop_recovery(self, outcome, *, stop_error=False):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new = "a" * 40, "b" * 40
            release = root / new
            state = {key: root / key for key in ("config", "current", "dropin")}
            state["current"].symlink_to(root / old)
            args = promotion_args(root, old, new)
            # An isolated cgroup root keeps the stop/confirm proofs host-independent.
            listener = socket.socket()
            self.addCleanup(listener.close)
            listener.bind(("127.0.0.1", 0))
            args.port = listener.getsockname()[1]
            legacy_port = args.port
            if outcome == "legacy_busy_candidate":
                with socket.socket() as free:
                    free.bind(("127.0.0.1", 0))
                    legacy_port = free.getsockname()[1]
            original = json.dumps({"sourceSha": old, "webPort": legacy_port}).encode()
            state["config"].write_bytes(original)
            if outcome in ("busy", "legacy_busy_candidate"):
                listener.listen()
            else:
                listener.close()
            cgroup = root / "cgroup"
            (cgroup / "herder.service").mkdir(parents=True)
            (cgroup / "cgroup.controllers").touch()
            (cgroup / "herder.service" / "cgroup.events").write_text(f"populated {int(outcome == 'populated')}\n")
            active = "LoadState=loaded\nActiveState=active\nMainPID=42\nControlGroup=/herder.service\nTriggeredBy=\nInvocationID=fixture\n"
            inactive = "LoadState=loaded\nActiveState=inactive\nMainPID=0\nControlGroup=\nTriggeredBy=\n"
            shows, stops, starts, cleared = [], [], [], []
            def command(argv, **kwargs):
                if argv[:3] == ["systemctl", "--user", "show"]:
                    shows.append(argv)
                    if len(shows) == 1:
                        return Mock(stdout=active)
                    if outcome == "legacy_busy_candidate" and len(shows) == 2:
                        return Mock(stdout=inactive)
                    if (not stop_error and len(shows) == 2) or outcome == "readback_error":
                        raise rollout.subprocess.CalledProcessError(1, argv)
                    self.assertLess(len(shows), 400, "read-only recovery is bounded")
                    if outcome == "changed":
                        state["dropin"].write_bytes(b"concurrent change")
                    if cleared and outcome in ("timeout", "failed", "legacy_busy_candidate"):
                        return Mock(stdout=inactive)  # reset-failed cleared the unit; no process was left
                    if outcome not in ("inactive", "active"):
                        result = "exit-code" if outcome == "failed" else "timeout"
                        pid = 42 if outcome == "live_pid" else 0
                        return Mock(stdout=inactive.replace("inactive", "failed").replace("PID=0", f"PID={pid}") + f"Result={result}\n")
                    return Mock(stdout=active if outcome == "active" else inactive)
                if argv == ["systemctl", "--user", "stop", args.unit]:
                    stops.append(argv)
                    if stop_error:
                        raise rollout.subprocess.CalledProcessError(1, argv)
                    return Mock(returncode=0)
                if argv == ["systemctl", "--user", "daemon-reload"]:
                    return Mock(returncode=0)
                if argv == ["systemctl", "--user", "reset-failed", args.unit]:
                    cleared.append(argv)
                    return Mock(returncode=0)
                self.assertEqual(argv, ["systemctl", "--user", "start", args.unit])
                self.assertEqual(state["config"].read_bytes(), original)
                self.assertEqual(state["current"].readlink(), root / old)
                self.assertFalse(state["dropin"].exists())
                starts.append(old)
                return Mock(returncode=0)
            real_quiesce = rollout.quiesce_unit
            real_confirm = rollout.confirm_unit_stopped
            def quiesce(unit, **kwargs):
                return real_quiesce(unit, cgroup, **kwargs)
            def confirm(unit, group, *_, **kwargs):
                return real_confirm(unit, group, cgroup, **kwargs)
            with (patch.object(rollout, "paths", return_value=state),
                  patch.object(rollout, "candidate", return_value=(release, {"binary_sha256": "fixture"})),
                  patch.object(rollout, "quiesce_unit", side_effect=quiesce),
                  patch.object(rollout, "confirm_unit_stopped", side_effect=confirm, create=True),
                  patch.object(rollout.sys, "stdin", io.StringIO("yes\n")),
                  patch.object(rollout.sys, "stderr", io.StringIO()) as diagnostic,
                  patch.object(rollout.subprocess, "run", side_effect=command)):
                with self.assertRaises((ValueError, RuntimeError, rollout.subprocess.CalledProcessError)):
                    rollout.apply(args, Mock())
            self.assertEqual(len(stops), 1, "an ambiguous stop must never be repeated")
            self.assertIn("human_request", diagnostic.getvalue())
            self.assertGreaterEqual(len(shows), 2 if stop_error else 3, "recovery must obtain fresh process evidence")
            # Nothing changed on disk, so the unit is started again however the stop ended,
            # except when somebody else has changed the service files meanwhile.
            self.assertEqual(starts, [] if outcome == "changed" else [old])
            if outcome == "changed":
                self.assertEqual(state["dropin"].read_bytes(), b"concurrent change")
            self.assertEqual(state["config"].read_bytes(), original)
class QuiesceAndLock(SettleClock, unittest.TestCase):
    def test_timeout_requires_positive_proof(self):
        for result, pid, proof, expected in [
            ("timeout", "0", False, False), ("timeout", "0", True, True),
            ("timeout", "42", True, False), ("exit-code", "0", True, False),
        ]:
            status = {"ActiveState": "failed", "Result": result, "MainPID": pid,
                      "ControlGroup": "/herder.service", "LoadState": "loaded", "TriggeredBy": ""}
            self.assertEqual(rollout.unit_is_stopped(status, True, proof), expected)

    def test_quiescence_evidence(self):
        for lines, exists, empty in [
            (None, False, True), (None, True, False), ([], True, False),
            (["populated 0", "frozen 0"], True, True), (["populated 1"], True, False),
            (["populated 0", "populated 1"], True, False),
        ]:
            self.assertEqual(rollout.pair.group_empty(lines, exists), empty)
        for port, available, expected in [(0, True, False), (True, True, False),
                                         (65536, True, False), (1234, False, False), (1234, True, True)]:
            self.assertEqual(rollout.pair.port_ready(port, available), expected)

    def test_only_snapshots_in_write_order_are_recoverable(self):
        old, new = (b"a", None, "a"), (b"b", b"launch", "b")
        for snapshot, phase, allowed in [
            (old, "confirm_previous_stop", True), (new, "confirm_previous_stop", False),
            (old, "stop_candidate", False), (new, "stop_candidate", True),
            ((b"a", b"launch", "a"), "restore", True), ((b"b", b"launch", "a"), "restore", True),
            ((b"b", None, "b"), "restore", False), ((b"a", b"other", "a"), "restore", False),
        ]:
            self.assertEqual(rollout.pair.recoverable(phase, snapshot, old, new), allowed)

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
            def after(state, pid):
                return f"LoadState=loaded\nActiveState={state}\nMainPID={pid}\nControlGroup=\nTriggeredBy=\n"
            stop = ["systemctl", "--user", "stop", "herder.service"]
            reset = ["systemctl", "--user", "reset-failed", "herder.service"]
            # (readback after the stop, further systemctl answers, expected commands, allowed)
            for name, readback, more, commands, allowed in [
                ("inactive", after("inactive", "0"), [], [stop], True),
                ("failed without a process is reset", after("failed", "0"), [Mock(), Mock(stdout=after("inactive", "0"))],
                 [stop, reset], True),
                ("a process that never leaves", after("inactive", "42"), [], [stop], False),
            ]:
                with self.subTest(name):
                    with patch.object(rollout.subprocess, "run", side_effect=[
                        Mock(stdout=failed), Mock(), Mock(stdout=readback), *more,
                    ] + ([Mock(stdout=readback)] * 200 if not allowed else [])) as systemctl:
                        if allowed:
                            rollout.quiesce_unit("herder.service", root)
                        else:
                            with self.assertRaisesRegex(ValueError, "unit_not_stoppable"):
                                rollout.quiesce_unit("herder.service", root)
                        seen = [call.args[0] for call in systemctl.call_args_list if call.args[0][2] != "show"]
                        self.assertEqual(seen, commands)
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
                with self.assertRaisesRegex(ValueError, "unit_not_stoppable"):
                    rollout.quiesce_unit("herder.service", root)
            with patch.object(rollout.subprocess, "run", side_effect=[
                Mock(stdout=active), Mock(), rollout.subprocess.CalledProcessError(1, ["systemctl", "show"]),
            ]) as systemctl:
                with self.assertRaises(rollout.subprocess.CalledProcessError):
                    rollout.quiesce_unit("herder.service", root)
                self.assertEqual(systemctl.call_count, 3)
    def test_rollback_quiescence_action_decides_recovery(self):
        cases = [
            (False, False, False, "unchanged"),
            (True, False, False, "restore"),
            (False, True, False, "confirm_previous_stop"),
            (True, True, False, "restore"),
            (False, False, True, "stop_candidate"),
            (True, True, True, "stop_candidate"),
        ]
        for quiesced, stop_attempted, candidate_started, expected in cases:
            with self.subTest(quiesced=quiesced, stop_attempted=stop_attempted,
                              candidate_started=candidate_started):
                self.assertEqual(rollout.rollback_quiescence_action(quiesced, stop_attempted, candidate_started),
                                 expected)
    def test_enrollment_transition_refuses_only_plain_over_paired_promote(self):
        paired, plain = {"config": "/x"}, None
        cases = [
            (plain, plain, False, None),
            (paired, plain, False, "enrollment_would_be_dropped"),
            (paired, plain, True, None),
            (paired, paired, False, None),
            (plain, paired, False, None),
        ]
        for old_runtime, runtime, restoring, expected in cases:
            with self.subTest(old=bool(old_runtime), new=bool(runtime), restoring=restoring):
                self.assertEqual(rollout.enrollment_transition_error(old_runtime, runtime, restoring=restoring),
                                 expected)
    def test_rollout_lock_paths_are_unit_scoped_and_catalog_scoped(self):
        # Isolated home: the test must never take the real rollout lock files.
        with tempfile.TemporaryDirectory() as directory, \
                patch.object(rollout.Path, "home", return_value=Path(directory)):
            unit_lock, catalog_lock = rollout.rollout_lock_paths(Path(directory) / "fleet", "agent-herder.service")
            self.assertTrue(str(unit_lock).startswith(str(directory)), "lock must live under the isolated home")
            self.assertEqual(catalog_lock, Path(directory) / "fleet" / ".rollout.lock")
            other_unit, _ = rollout.rollout_lock_paths(Path("/other-fleet"), "other.service")
            self.assertNotEqual(unit_lock, other_unit, "one systemd unit must have one lock everywhere")
            with rollout.RolloutLock(unit_lock):
                with self.assertRaisesRegex(ValueError, "rollout_busy"):
                    rollout.RolloutLock(unit_lock)
    def test_rollout_lock_is_exclusive(self):
        with tempfile.TemporaryDirectory() as directory:
            lock_path = Path(directory) / ".rollout.lock"
            with rollout.RolloutLock(lock_path):
                with self.assertRaisesRegex(ValueError, "rollout_busy"):
                    rollout.RolloutLock(lock_path)
            with rollout.RolloutLock(lock_path):
                lock_path.write_text("released and reacquired\n")
            with rollout.RolloutLock(lock_path) as lock:
                self.assertIsNone(lock.assert_healthy())
class CatalogSelection(unittest.TestCase):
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

    def test_candidate_copies_and_checks_workflow_compiler(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            artifact = root / "artifact"
            compiler = artifact / "typescript"
            (compiler / "lib").mkdir(parents=True)
            for name in ("lib/typescript.js", "lib/lib.es2020.d.ts", "LICENSE.txt", "ThirdPartyNoticeText.txt"):
                (compiler / name).write_text(name)
            script = "module.exports = { ScriptTarget: {} };\n"
            (compiler / "lib/typescript.js").write_text(script)
            binary = artifact / "herder-http"
            binary.write_bytes(b"fixture")
            binary.chmod(0o500)
            catalog = root / "fleet"
            sha = "a" * 40
            manifest = builder.build_candidate(binary, catalog, sha, 18787)
            self.assertEqual(builder.build_candidate(binary, catalog, sha, 18787), manifest)
            (compiler / "lib/typescript.js").unlink()
            release, read_back = rollout.candidate(catalog, sha)
            self.assertEqual(read_back, manifest)
            installed = release / "typescript/lib/typescript.js"
            self.assertEqual(installed.read_text(), script)
            installed.write_text("changed")
            with self.assertRaisesRegex(ValueError, "workflow compiler digest mismatch"):
                rollout.candidate(catalog, sha)
class WorkflowCompilerBundle(unittest.TestCase):
    def test_release_whose_compiler_does_not_load_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            compiler = root / "artifact/typescript"
            (compiler / "lib").mkdir(parents=True)
            for name in ("lib/typescript.js", "lib/lib.es2020.d.ts", "LICENSE.txt", "ThirdPartyNoticeText.txt"):
                (compiler / name).write_text(name)
            (compiler / "lib/typescript.js").write_text("module.exports = { ScriptTarget: {} };\n")
            binary = root / "artifact/herder-http"
            binary.write_bytes(b"fixture")
            binary.chmod(0o500)
            (root / "package.json").write_text('{"type": "module"}\n')
            with self.assertRaisesRegex(ValueError, "workflow compiler does not load"):
                builder.build_candidate(binary, root / "fleet", "a" * 40, 18787)

    def test_packed_compiler_loads_under_an_es_module_folder(self):
        # server-100 keeps releases under a package.json with "type": "module".
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "source"
            (source / "lib").mkdir(parents=True)
            (source / "lib/typescript.js").write_text("module.exports = { ScriptTarget: 1 };\n")
            for name in ("lib/lib.es2020.d.ts", "LICENSE.txt", "ThirdPartyNoticeText.txt"):
                (source / name).write_text(name)
            (source / "package.json").write_text('{"name": "typescript"}\n')
            host = root / "host"
            host.mkdir()
            (host / "package.json").write_text('{"type": "module"}\n')
            compiler_bundle.pack_compiler(source, host / "typescript")
            loaded = subprocess.run(
                ["node", "-e", "process.stdout.write(String(require(process.argv[1]).ScriptTarget))",
                 str(host / "typescript/lib/typescript.js")], capture_output=True, text=True, check=True)
            self.assertEqual(loaded.stdout, "1")


if __name__ == "__main__":
    unittest.main()
