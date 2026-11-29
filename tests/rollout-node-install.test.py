"""Focused release-installer invariants; no service or configuration mutations."""
import importlib.util
import http.client
import json
import os
import pathlib
import plistlib
import subprocess
import sys
import tempfile
import unittest
import urllib.error
from contextlib import ExitStack
from unittest.mock import patch, Mock

ROOT = pathlib.Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("rollout_node", ROOT / "deploy/fleet/rollout-node.py")
rollout = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(rollout)
SPEC_CANDIDATE = importlib.util.spec_from_file_location(
    "rollout_candidate", ROOT / "deploy/fleet/rollout-candidate.py")
candidate = importlib.util.module_from_spec(SPEC_CANDIDATE)
SPEC_CANDIDATE.loader.exec_module(candidate)


class RolloutNodeInstallTests(unittest.TestCase):
    def test_darwin_candidate_stops_before_release_mutation_and_restores_on_failure(self):
        from types import SimpleNamespace
        from unittest.mock import Mock
        for failure in (False, True):
            with self.subTest(preparationFailure=failure), tempfile.TemporaryDirectory() as temporary:
                events = []
                fleet = pathlib.Path(temporary)
                handoff = Mock()
                handoff.stop.side_effect = lambda: events.append("stop")
                handoff.restore_if_still_owned.side_effect = lambda: events.append("restore_if_still_owned")
                def capture(*args):
                    events.append("proof")
                    return handoff
                def install(argv, stopped_generation, release_gate):
                    self.assertIs(stopped_generation, handoff)
                    events.append("switch_and_restart")
                    return 0
                helper = SimpleNamespace(DarwinStoppedGeneration=capture, _main=install)
                loader = Mock()
                spec = SimpleNamespace(loader=loader)
                args = SimpleNamespace(fleet_dir=str(fleet), sha="a"*40, previous_sha="b"*40,
                    archive="fixture.tar", restart_cmd="launchctl kickstart -k user/501/owned",
                    web_port=18789, unit="owned", state_dir="/state")
                def unpack(*args):
                    events.append("unpack")
                    if failure: raise ValueError("isolated_preparation_failure")
                with (patch.object(candidate.sys, "platform", "darwin"),
                      patch.object(candidate.importlib.util, "spec_from_file_location", return_value=spec),
                      patch.object(candidate.importlib.util, "module_from_spec", return_value=helper),
                      patch.object(candidate, "trim_releases", side_effect=lambda *a, **kw: events.append("trim")),
                      patch.object(candidate, "unpack_release", side_effect=unpack)):
                    if failure:
                        with self.assertRaisesRegex(ValueError, "isolated_preparation_failure"):
                            candidate._leased_node_side_fleet(args, Mock())
                    else:
                        self.assertEqual(candidate._leased_node_side_fleet(args, Mock()), 0)
                self.assertEqual(events, ["proof", "stop", "trim", "unpack"] +
                    ([] if failure else ["switch_and_restart"]) + ["restore_if_still_owned"])

    def test_darwin_handoff_refuses_changed_owner_and_is_single_use(self):
        with tempfile.TemporaryDirectory() as temporary:
            fleet = pathlib.Path(temporary)
            config = fleet / "node-config.json"
            config.write_bytes(b"fixture")
            handoff = rollout.DarwinStoppedGeneration.__new__(rollout.DarwinStoppedGeneration)
            handoff.fleet, handoff.label, handoff.previous_sha = fleet, "owned", "b"*40
            handoff.config_bytes, handoff.current, handoff.plist_sha = b"fixture", "releases/old", "same"
            handoff.proof = {"pid": "123", "plist": "/owned.plist", "program": "/owned-python"}
            handoff.owned_pids, handoff.port, handoff.used = ["123", "124"], 18789, False
            changed = subprocess.CompletedProcess([], 0,
                "path = /owned.plist\nstate = running\npid = 999\nprogram = /owned-python\n", "")
            with (patch.object(rollout.os, "readlink", return_value="releases/old"),
                  patch.object(rollout, "sha256", return_value="same"),
                  patch.object(rollout.subprocess, "run", return_value=changed) as run):
                with self.assertRaisesRegex(ValueError, "owner_changed"):
                    handoff.check_stopped()
                self.assertEqual(run.call_count, 1)
            with patch.object(handoff, "check_stopped"):
                handoff.consume(fleet, "owned", "b"*40)
                with self.assertRaisesRegex(ValueError, "consumed"):
                    handoff.consume(fleet, "owned", "b"*40)

    def test_darwin_failure_restoration_targets_only_unchanged_stopped_owner(self):
        handoff = rollout.DarwinStoppedGeneration.__new__(rollout.DarwinStoppedGeneration)
        handoff.fleet, handoff.label, handoff.previous_sha, handoff.port = pathlib.Path("/fleet"), "owned", "b"*40, 18789
        handoff.release_gate, handoff.candidate_sha = Mock(), "a"*40
        handoff.restart_command = ["launchctl", "kickstart", "-k", "user/501/owned"]
        with (patch.object(rollout, "running_release", return_value=""),
              patch.object(handoff, "check_stopped") as check,
              patch.object(rollout, "restart", return_value=subprocess.CompletedProcess([], 0)) as restart,
              patch.object(rollout, "canonical_mcp_bearer", return_value="isolated-existing-token"),
              patch.object(rollout, "wait_release_ready", return_value={"reason": "ready"}) as ready):
            handoff.restore_if_still_owned()
            restart.assert_called_once_with(handoff.restart_command)
            self.assertEqual(ready.call_args.args[1], "b"*40)
            self.assertEqual(ready.call_args.kwargs["canonical_bearer"], "isolated-existing-token")
            restart.reset_mock()
            check.side_effect = ValueError("launchagent_owner_changed")
            with self.assertRaisesRegex(ValueError, "owner_changed"):
                handoff.restore_if_still_owned()
            restart.assert_not_called()

    def test_darwin_canonical_secret_is_reused_without_issuing_credentials(self):
        import hashlib
        import json
        token = "isolated-existing-canonical-token"
        target = "a" * 40
        class Reply:
            status = 200
            def __enter__(self): return self
            def __exit__(self, *args): pass
            def read(self, limit): return b"{}"
        with tempfile.TemporaryDirectory() as temporary:
            home = pathlib.Path(temporary)
            base = home / ".config" / "agent-herder"
            base.mkdir(parents=True)
            env = base / "herder.env"
            secrets = base / "secrets.json"
            env.write_text("AGENT_HERDER_HTTP_TOKEN=sha256:" + hashlib.sha256(token.encode()).hexdigest()[:16] + "\n")
            secrets.write_text(json.dumps({"version": 1, "secrets": {"AGENT_HERDER_HTTP_TOKEN": token}}))
            env.chmod(0o600)
            secrets.chmod(0o600)
            with (patch.object(rollout.sys, "platform", "darwin"),
                  patch.object(rollout.Path, "home", return_value=home),
                  patch.object(rollout, "process_environment_value", side_effect=AssertionError("no /proc credential on Darwin")),
                  patch.object(rollout, "running_release", return_value=target),
                  patch.object(rollout, "http_status", return_value=200),
                  patch.object(rollout.urllib.request, "urlopen", return_value=Reply()) as request):
                bearer = rollout.canonical_mcp_bearer("label")
                result = rollout.wait_release_ready(home, target, 18789, "label", "unit", canonical_bearer=bearer)
                self.assertEqual(result["reason"], "ready")
                self.assertEqual(request.call_count, 1)
                sent = request.call_args.args[0]
                self.assertTrue(sent.full_url.endswith("/mcp"))
                self.assertEqual(sent.get_header("Authorization"), "Bearer " + token)
                request.reset_mock()
                request.side_effect = urllib.error.HTTPError(sent.full_url, 401, "unauthorized", {}, None)
                result = rollout.wait_release_ready(home, target, 18789, "label", "unit", canonical_bearer=bearer)
                self.assertEqual(result["reason"], "mcp_refused")
                self.assertEqual(request.call_count, 1)  # No issue/revoke even on refusal.
                secrets.write_text(json.dumps({"secrets": {"AGENT_HERDER_HTTP_TOKEN": "wrong-fixture"}}))
                with self.assertRaisesRegex(ValueError, "fingerprint_mismatch"):
                    rollout.canonical_mcp_bearer("label")
                secrets.chmod(0o644)
                with self.assertRaisesRegex(ValueError, "unverified"):
                    rollout.canonical_mcp_bearer("label")

    def test_release_readiness_ignores_old_listener_and_retries_transient_new_startup(self):
        clock = [0.0]
        target = "a" * 40
        releases = iter(["b" * 40, target, target, target])
        statuses = iter([0, 200, 200])
        def sleep(seconds): clock[0] += seconds
        with (patch.object(rollout.time, "monotonic", side_effect=lambda: clock[0]),
              patch.object(rollout.time, "sleep", side_effect=sleep),
              patch.object(rollout, "running_release", side_effect=lambda *args: next(releases)),
              patch.object(rollout, "http_status", side_effect=lambda *args, **kw: next(statuses)) as http,
              patch.object(rollout, "mcp_status", return_value=200) as mcp,
              patch.object(rollout, "process_environment_value", return_value="")):
            result = rollout.wait_release_ready(pathlib.Path("/fleet"), target, 18789, "label", "unit", budget_seconds=10)
        self.assertEqual(result["reason"], "ready")
        self.assertEqual(result["live_sha"], target)
        self.assertEqual(http.call_count, 3)
        self.assertEqual(mcp.call_count, 1)
        self.assertEqual(clock[0], 4)

    def test_release_readiness_bounds_persistent_failure_and_preserves_auth_refusals(self):
        target = "a" * 40
        for status, expected in [(0, "startup_deadline"), (503, "startup_deadline"), (401, "sessions_refused"), (409, "sessions_refused")]:
            with self.subTest(status=status):
                clock = [0.0]
                def sleep(seconds): clock[0] += seconds
                with (patch.object(rollout.time, "monotonic", side_effect=lambda: clock[0]),
                      patch.object(rollout.time, "sleep", side_effect=sleep),
                      patch.object(rollout, "running_release", return_value=target),
                      patch.object(rollout, "http_status", return_value=status),
                      patch.object(rollout, "mcp_status") as mcp,
                      patch.object(rollout, "process_environment_value", return_value="")):
                    result = rollout.wait_release_ready(pathlib.Path("/fleet"), target, 18789, "label", "unit", budget_seconds=6)
                self.assertEqual(result["reason"], expected)
                self.assertLessEqual(clock[0], 6)
                mcp.assert_not_called()

    def test_release_readiness_does_not_replay_unknown_tokenless_mcp_issue(self):
        with (patch.object(rollout, "running_release", return_value="a" * 40),
              patch.object(rollout, "http_status", return_value=200),
              patch.object(rollout, "mcp_status", return_value=0) as mcp,
              patch.object(rollout, "process_environment_value", return_value="")):
            result = rollout.wait_release_ready(pathlib.Path("/fleet"), "a" * 40, 18789, "label", "unit")
        self.assertEqual(result["reason"], "mcp_credential_outcome_unknown")
        self.assertEqual(mcp.call_count, 1)

    def test_node_side_reuses_admitted_gate_in_process(self):
        from types import SimpleNamespace
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            gate = Mock()
            install = Mock(return_value=0)
            helper = SimpleNamespace(_main=install)
            spec = SimpleNamespace(loader=Mock())
            args = SimpleNamespace(fleet_dir=str(root), sha="a"*40, previous_sha="b"*40,
                archive="fixture.tar", restart_cmd="systemctl restart test", web_port=18789,
                unit="test.service", state_dir="/state")
            with (patch.object(candidate.sys, "platform", "linux"),
                  patch.object(candidate.importlib.util, "spec_from_file_location", return_value=spec),
                  patch.object(candidate.importlib.util, "module_from_spec", return_value=helper),
                  patch.object(candidate, "trim_releases"), patch.object(candidate, "unpack_release")):
                self.assertEqual(candidate._leased_node_side_fleet(args, gate), 0)
            self.assertIs(install.call_args.kwargs["release_gate"], gate)

    def test_darwin_fleet_launcher_resolves_exact_active_user_domain_agent(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = pathlib.Path(temporary)
            fleet = home / ".local/share/agent-herder/fleet"
            fleet.mkdir(parents=True)
            watchdog = fleet / "mac-node-watchdog.py"
            watchdog.write_text("# installed watchdog\n")
            python = home / "Python"
            python.write_text("")
            python.chmod(0o700)
            plist_path = home / "Library/LaunchAgents/org.example.herder.plist"
            plist_path.parent.mkdir(parents=True)
            plist_path.write_bytes(plistlib.dumps({
                "Label": "org.example.herder",
                "ProgramArguments": [str(python), "-I", "-S", "-B", str(watchdog)],
                "RunAtLoad": True,
                "KeepAlive": False,
            }))
            plist_path.chmod(0o600)
            def launchctl(args, **kwargs):
                if args[-1].startswith("gui/"):
                    return subprocess.CompletedProcess(args, 113, "", "Could not find service")
                return subprocess.CompletedProcess(args, 0,
                    f"\tpath = {plist_path}\n\tstate = running\n\tprogram = {python}\n\tpid = 456\n", "")
            plist_path.chmod(0o600)
            with (patch.object(rollout.Path, "home", return_value=home),
                  patch.object(rollout.os, "getuid", return_value=os.getuid()),
                  patch.object(rollout.subprocess, "run", side_effect=launchctl)):
                proof = rollout.darwin_fleet_launchd_proof(fleet, "org.example.herder")
            self.assertEqual(proof["domain"], f"user/{os.getuid()}")
            self.assertEqual(proof["pid"], "456")

    def test_darwin_fleet_launcher_refuses_unrelated_program_arguments(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = pathlib.Path(temporary)
            fleet = home / ".local/share/agent-herder/fleet"
            fleet.mkdir(parents=True)
            (fleet / "mac-node-watchdog.py").write_text("# installed watchdog\n")
            plist_path = home / "Library/LaunchAgents/org.example.herder.plist"
            plist_path.parent.mkdir(parents=True)
            plist_path.write_bytes(plistlib.dumps({
                "Label": "org.example.herder",
                "ProgramArguments": ["/usr/bin/python3", "-I", "-S", "-B", "/tmp/other.py"],
                "RunAtLoad": True,
                "KeepAlive": False,
            }))
            plist_path.chmod(0o600)
            with (patch.object(rollout.Path, "home", return_value=home),
                  patch.object(rollout.os, "getuid", return_value=os.getuid())):
                with self.assertRaisesRegex(ValueError, "launchagent_program_mismatch"):
                    rollout.darwin_fleet_launchd_proof(fleet, "org.example.herder")

    @patch.object(rollout, "canonical_mcp_bearer", return_value="fixture-only")
    def test_darwin_fleet_install_uses_verified_launchd_domain_and_never_systemd(self, _bearer):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            fleet = root / "fleet"
            previous = "af06240abbe0a9567289b40e0e44328ee49e1942"
            target = "6549b34255adb669782f8f07f5b7b852045fd708"
            (fleet / "releases" / previous / "dist").mkdir(parents=True)
            (fleet / "releases" / target / "dist").mkdir(parents=True)
            (fleet / "current").symlink_to(fleet / "releases" / previous)
            config = fleet / "node-config.json"
            config.write_text(__import__("json").dumps({"sourceSha": previous, "nodeBin": "/usr/bin/node"}))
            label = "org.example.herder"
            restart_cmd = f"launchctl kickstart -k user/{os.getuid()}/{label}"
            argv = ["rollout-node.py", "--fleet-dir", str(fleet), "--sha", target,
                    "--port", "19091", "--restart-cmd", restart_cmd,
                    "--previous-sha", previous, "--unit", label, "--launchd-label", label, "--kind", "fleet"]
            order = []
            with (patch.object(sys, "argv", argv),
                  patch.object(sys, "platform", "darwin"),
                  patch.object(rollout.Path, "home", return_value=root),
                  patch.object(rollout, "disarm_state", return_value="armed"),
                  patch.object(rollout, "system_pause_state", return_value="inactive"),
                  patch.object(rollout, "process_environment_value", return_value="/state"),
                  patch.object(rollout, "prepare_packages", return_value="unchanged"),
                  patch.object(rollout, "verify_payload", return_value={
                      "source_sha_ok": True, "missing": [], "extra": [], "mismatched": []}),
                  patch.object(rollout, "release_budget", return_value=(2, 0)),
                  patch.object(rollout, "package_resolution", return_value="resolved"),
                  patch.object(rollout, "wait_codex_socket", return_value=True),
                  patch.object(rollout, "darwin_fleet_launchd_proof", return_value={
                      "domain": f"user/{os.getuid()}", "pid": "456"}),
                  patch.object(rollout, "unit_entrypoint", side_effect=AssertionError("systemd must not be used")),
                  patch.object(rollout, "restart", side_effect=lambda command: (
                      order.append(command) or subprocess.CompletedProcess(command, 0, "", ""))),
                  patch.object(rollout, "wait_port", return_value=True),
                  patch.object(rollout, "running_release", return_value=target),
                  patch.object(rollout, "http_status", return_value=200),
                  patch.object(rollout, "mcp_status", return_value=200),
                  patch.object(rollout.time, "sleep")):
                self.assertEqual(rollout._main(release_gate=Mock()), 0)
            self.assertEqual(order, [["launchctl", "kickstart", "-k", f"user/{os.getuid()}/{label}"]])
            self.assertEqual(__import__("json").loads(config.read_text())["sourceSha"], target)
            self.assertEqual((fleet / "current").resolve(), fleet / "releases" / target)

    def test_readiness_authenticates_after_401_and_revokes_ephemeral_owner_token(self):
        calls = []
        class Reply:
            status = 200
            def __init__(self, body): self.body = body
            def __enter__(self): return self
            def __exit__(self, *args): pass
            def read(self, limit): return self.body
        def respond(request, **kwargs):
            import json
            calls.append(request)
            if request.full_url.endswith('/mcp'):
                if request.get_header('Authorization') != 'Bearer isolated-fixture-token':
                    raise urllib.error.HTTPError(request.full_url, 401, 'unauthorized', {}, None)
                return Reply(b'{}')
            payload = json.loads(request.data)
            if payload['action'] == 'issue': return Reply(b'{"token":"isolated-fixture-token","record":{"id":"fixture-token-id"}}')
            self.assertEqual(payload, {'action':'revoke','id':'fixture-token-id'})
            return Reply(b'{"record":{"id":"fixture-token-id","revokedAt":"now"}}')
        with patch.object(rollout, 'process_environment_value', return_value=''), patch.object(rollout.urllib.request, 'urlopen', side_effect=respond):
            self.assertEqual(rollout.mcp_status(18791), 200)
        self.assertEqual(len(calls), 4)
        self.assertEqual(calls[1].get_header('Origin'), 'http://127.0.0.1:18791')

    def test_linux_release_identity_comes_from_absolute_entrypoint_argument(self):
        with tempfile.TemporaryDirectory() as temporary:
            fleet = pathlib.Path(temporary) / "fleet"
            sha = "6549b34255adb669782f8f07f5b7b852045fd708"
            entrypoint = fleet / "releases" / sha / "dist" / "index.js"
            cmdline = b"/usr/local/bin/node\0" + os.fsencode(entrypoint) + b"\0"
            self.assertEqual(rollout.release_from_cmdline(cmdline, fleet), sha)
            self.assertEqual(rollout.release_from_cmdline(b"node\0dist/index.js\0", fleet), "")
            self.assertEqual(rollout.release_from_cmdline(
                b"node\0" + os.fsencode(pathlib.Path(temporary) / "releases" / sha / "dist/index.js"), fleet), "")

    def test_linux_release_budget_excludes_rollback_hardlinks(self):
        with tempfile.TemporaryDirectory() as temporary:
            fleet = pathlib.Path(temporary)
            releases = fleet / "releases"
            first = releases / "first" / "node_modules" / "shared-package"
            second = releases / "second" / "node_modules" / "shared-package"
            first.parent.mkdir(parents=True)
            second.parent.mkdir(parents=True)
            first.write_bytes(b"x" * 65536)
            second.hardlink_to(first)
            candidate = releases / "second"
            entrypoint = candidate / "dist" / "index.js"
            entrypoint.parent.mkdir(parents=True)
            entrypoint.write_bytes(b"candidate-owned bytes")
            paths = [candidate, *candidate.rglob("*")]
            expected = sum(path.lstat().st_blocks * 512 for path in paths if path != second)
            with patch.object(rollout.sys, "platform", "linux"):
                self.assertEqual(rollout.release_budget(fleet, "second"), (2, expected))
                self.assertTrue(rollout.release_budget_admitted(*rollout.release_budget(fleet, "second")))

    def test_systemd_exec_dropin_update_preserves_exact_rollback_and_restores_it(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = pathlib.Path(temporary)
            unit = "agent-herder.service"
            dropin = rollout.systemd_release_dropin_path(unit, home)
            dropin.parent.mkdir(parents=True)
            original = b"[Service]\nEnvironment=KEEP=1\nExecStart=/old/node /old/index.js\n"
            dropin.write_bytes(original)
            dropin.chmod(0o640)
            sha = "6549b34255adb669782f8f07f5b7b852045fd708"
            release = home / "agents-projects" / ".fleet" / "releases" / sha
            snapshot = rollout.preserve_systemd_release_dropin(dropin, sha)
            self.assertEqual(rollout.preserve_systemd_release_dropin(dropin, sha), snapshot)
            rollout.write_systemd_release_dropin(dropin, "/usr/local/bin/node", release, sha)
            installed = dropin.read_text()
            self.assertIn("ExecStart=\n", installed)
            self.assertIn(f"ExecStart=/usr/local/bin/node {release}/dist/index.js\n", installed)
            self.assertEqual(snapshot.exists(), True)
            self.assertEqual(dropin.stat().st_mode & 0o777, 0o640)
            rollout.restore_systemd_release_dropin(dropin, snapshot, sha)
            self.assertEqual(dropin.read_bytes(), original)
            self.assertEqual(dropin.stat().st_mode & 0o777, 0o640)

    def test_systemd_exec_dropin_rollback_removes_new_file_when_original_was_absent(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = pathlib.Path(temporary)
            dropin = rollout.systemd_release_dropin_path("agent-herder.service", home)
            sha = "6549b34255adb669782f8f07f5b7b852045fd708"
            snapshot = rollout.preserve_systemd_release_dropin(dropin, sha)
            rollout.write_systemd_release_dropin(
                dropin, "/usr/local/bin/node", home / "releases" / sha, sha)
            self.assertTrue(dropin.exists())
            rollout.restore_systemd_release_dropin(dropin, snapshot, sha)
            self.assertFalse(dropin.exists())

    def test_linux_install_wires_dropin_reload_before_restart_and_accepts_entrypoint_readback(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            fleet = root / "fleet"
            previous = "af06240abbe0a9567289b40e0e44328ee49e1942"
            target = "6549b34255adb669782f8f07f5b7b852045fd708"
            (fleet / "releases" / previous / "dist").mkdir(parents=True)
            (fleet / "releases" / target / "dist").mkdir(parents=True)
            (fleet / "current").symlink_to(fleet / "releases" / previous)
            config = fleet / "node-config.json"
            config.write_text(__import__("json").dumps({"sourceSha": previous, "nodeBin": "/usr/bin/node"}))
            argv = ["rollout-node.py", "--fleet-dir", str(fleet), "--sha", target,
                    "--port", "19091", "--restart-cmd", "systemctl --user restart agent-herder.service",
                    "--previous-sha", previous, "--unit", "agent-herder.service",
                    "--kind", "owner"]
            order = []

            def daemon_reload():
                order.append("reload")
                return True

            def restart(command):
                order.append("restart")
                return subprocess.CompletedProcess(command, 0, "", "")

            with (patch.object(sys, "argv", argv),
                  patch.object(rollout.Path, "home", return_value=root),
                  patch.object(rollout, "disarm_state", return_value="armed"),
                  patch.object(rollout, "system_pause_state", return_value="inactive"),
                  patch.object(rollout, "process_environment_value", return_value="/state"),
                  patch.object(rollout, "prepare_packages", return_value="unchanged"),
                  patch.object(rollout, "verify_payload", return_value={
                      "source_sha_ok": True, "missing": [], "extra": [], "mismatched": []}),
                  patch.object(rollout, "release_budget", return_value=(2, 0)),
                  patch.object(rollout, "package_resolution", return_value="resolved"),
                  patch.object(rollout, "wait_codex_socket", return_value=True),
                  patch.object(rollout, "systemd_daemon_reload", side_effect=daemon_reload),
                  patch.object(rollout, "restart", side_effect=restart),
                  patch.object(rollout, "wait_port", return_value=True),
                  patch.object(rollout, "running_release", return_value=target),
                  patch.object(rollout, "http_status", return_value=200),
                  patch.object(rollout, "mcp_status", return_value=200),
                  patch.object(rollout.time, "sleep")):
                self.assertEqual(rollout._main(release_gate=Mock()), 0)

            dropin = rollout.systemd_release_dropin_path("agent-herder.service", root)
            self.assertIn(f"{fleet}/releases/{target}/dist/index.js", dropin.read_text())
            self.assertEqual(order[:2], ["reload", "restart"])
            self.assertEqual(__import__("json").loads(config.read_text())["sourceSha"], target)
            self.assertEqual((fleet / "current").resolve(), fleet / "releases" / target)

    def test_fleet_node_install_writes_no_release_dropin_and_keeps_the_bootstrap(self):
        """A fleet node runs through bootstrap.py: the release is the current symlink.

        A release drop-in would replace the bootstrap with the release itself,
        and the node would take the port of the unit instead of the port of its
        own config. The drop-in must not be written for a fleet node.
        """
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            fleet = root / "fleet"
            previous = "af06240abbe0a9567289b40e0e44328ee49e1942"
            target = "6549b34255adb669782f8f07f5b7b852045fd708"
            (fleet / "releases" / previous / "dist").mkdir(parents=True)
            (fleet / "releases" / target / "dist").mkdir(parents=True)
            (fleet / "current").symlink_to(fleet / "releases" / previous)
            config = fleet / "node-config.json"
            config.write_text(__import__("json").dumps({"sourceSha": previous, "nodeBin": "/usr/bin/node"}))
            argv = ["rollout-node.py", "--fleet-dir", str(fleet), "--sha", target,
                    "--port", "19091", "--restart-cmd", "systemctl --user restart agent-herder-fleet.service",
                    "--previous-sha", previous, "--unit", "agent-herder-fleet.service",
                    "--kind", "fleet"]
            order = []

            def daemon_reload():
                order.append("reload")
                return True

            def restart(command):
                order.append("restart")
                return subprocess.CompletedProcess(command, 0, "", "")

            with (patch.object(sys, "argv", argv),
                  patch.object(rollout.Path, "home", return_value=root),
                  patch.object(rollout, "disarm_state", return_value="armed"),
                  patch.object(rollout, "system_pause_state", return_value="inactive"),
                  patch.object(rollout, "process_environment_value", return_value="/state"),
                  patch.object(rollout, "unit_entrypoint", return_value=(
                      "/usr/bin/python3 -I -S -B "
                      "/home/operator/.local/share/agent-herder/fleet/bootstrap.py")),
                  patch.object(rollout, "prepare_packages", return_value="unchanged"),
                  patch.object(rollout, "verify_payload", return_value={
                      "source_sha_ok": True, "missing": [], "extra": [], "mismatched": []}),
                  patch.object(rollout, "release_budget", return_value=(2, 0)),
                  patch.object(rollout, "package_resolution", return_value="resolved"),
                  patch.object(rollout, "wait_codex_socket", return_value=True),
                  patch.object(rollout, "systemd_daemon_reload", side_effect=daemon_reload),
                  patch.object(rollout, "restart", side_effect=restart),
                  patch.object(rollout, "wait_port", return_value=True),
                  patch.object(rollout, "running_release", return_value=target),
                  patch.object(rollout, "http_status", return_value=200),
                  patch.object(rollout, "mcp_status", return_value=200),
                  patch.object(rollout.time, "sleep")):
                self.assertEqual(rollout._main(release_gate=Mock()), 0)

            # The node was switched: the current symlink and the sourceSha.
            self.assertEqual(__import__("json").loads(config.read_text())["sourceSha"], target)
            self.assertEqual((fleet / "current").resolve(), fleet / "releases" / target)
            # The bootstrap of the node was not touched: no release drop-in exists.
            dropin = rollout.systemd_release_dropin_path("agent-herder-fleet.service", root)
            self.assertFalse(dropin.exists())
            unit_dir = root / ".config" / "systemd" / "user" / "agent-herder-fleet.service.d"
            self.assertEqual(sorted(item.name for item in unit_dir.iterdir()), []) if unit_dir.is_dir() else None
            # No daemon-reload: nothing of the unit changed.
            self.assertEqual(order, ["restart"])

    def test_fleet_node_install_refuses_a_unit_that_does_not_use_the_bootstrap(self):
        """A fleet unit that does not run the bootstrap is refused, nothing is switched."""
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            fleet = root / "fleet"
            previous = "af06240abbe0a9567289b40e0e44328ee49e1942"
            target = "6549b34255adb669782f8f07f5b7b852045fd708"
            (fleet / "releases" / previous / "dist").mkdir(parents=True)
            (fleet / "releases" / target / "dist").mkdir(parents=True)
            (fleet / "current").symlink_to(fleet / "releases" / previous)
            config = fleet / "node-config.json"
            config.write_text(__import__("json").dumps({"sourceSha": previous, "nodeBin": "/usr/bin/node"}))
            argv = ["rollout-node.py", "--fleet-dir", str(fleet), "--sha", target,
                    "--port", "19091", "--restart-cmd", "systemctl --user restart agent-herder-fleet.service",
                    "--previous-sha", previous, "--unit", "agent-herder-fleet.service",
                    "--kind", "fleet"]
            switched = []

            with (patch.object(sys, "argv", argv),
                  patch.object(rollout.Path, "home", return_value=root),
                  patch.object(rollout, "disarm_state", return_value="armed"),
                  patch.object(rollout, "system_pause_state", return_value="inactive"),
                  patch.object(rollout, "process_environment_value", return_value="/state"),
                  patch.object(rollout, "unit_entrypoint", return_value=(
                      "/usr/local/bin/node /home/operator/releases/x/dist/index.js")),
                  patch.object(rollout, "prepare_packages", return_value="unchanged"),
                  patch.object(rollout, "verify_payload", return_value={
                      "source_sha_ok": True, "missing": [], "extra": [], "mismatched": []}),
                  patch.object(rollout, "release_budget", return_value=(2, 0)),
                  patch.object(rollout, "package_resolution", return_value="resolved"),
                  patch.object(rollout, "wait_codex_socket", return_value=True),
                  patch.object(rollout, "switch_current", side_effect=lambda *a: switched.append(a)),
                  patch.object(rollout, "restart", side_effect=lambda *a: switched.append(a))):
                self.assertEqual(rollout._main(release_gate=Mock()), 1)
            self.assertEqual(switched, [])
            self.assertEqual(__import__("json").loads(config.read_text())["sourceSha"], previous)
            self.assertEqual((fleet / "current").resolve(), fleet / "releases" / previous)


class CanonicalOwnerInstallTests(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root = pathlib.Path(stack.enter_context(tempfile.TemporaryDirectory()))
        self.runtime = importlib.import_module("process-leases-ts-runtime")
        self.node = self.root / "node"
        self.node.write_bytes(b"fixture node")
        self.node.chmod(0o500)
        self.old, self.new = "a" * 40, "b" * 40
        self.unit = "agent-herder.service"
        self.release = self.root / "releases"
        for sha in (self.old, self.new):
            dist = self.release / sha / "dist"
            dist.mkdir(parents=True)
            for name in self.runtime.readiness.REQUIRED_FILES:
                (dist / name).write_text(sha)
            payload = {p.name: rollout.sha256(p) for p in dist.iterdir()}
            (dist / "fleet-deployment-manifest.json").write_text(json.dumps({"source_sha": sha, "payload": payload}))
        self.addCleanup(self.thaw)
        self.pin = self.runtime.freeze(self.release / self.old, self.old, self.node, self.root / "old.json")
        self.config = self.root / "node-config.json"
        self.config.write_text(json.dumps({"sourceSha": self.old, "nodeBin": str(self.node)}))
        rollout.switch_current(self.root, self.old)
        self.exe = rollout.systemd_release_dropin_path(self.unit, self.root)
        rollout.write_systemd_release_dropin(self.exe, str(self.node), self.release / self.old, self.old)
        self.env = self.exe.with_name("99-canonical-runtime.conf")
        self.env.write_text("[Service]\nEnvironment=AGENT_HERDER_CANONICAL_MODE=canonical\n"
                            f"Environment=AGENT_HERDER_TS_RUNTIME_MANIFEST={self.pin['manifest']}\n"
                            f"Environment=AGENT_HERDER_TS_RUNTIME_MANIFEST_SHA256={self.pin['manifest_sha256']}\n"
                            "UnsetEnvironment=NODE_OPTIONS LD_PRELOAD\n# keep these bytes\n")
        self.env.chmod(0o640)
        self.before = (self.exe.read_bytes(), self.env.read_bytes(), self.config.read_bytes())
        self.restarts = []
        self.reload_unit()
        self.running = self.loaded
        self.proof_error = None
        ready = dict(reason="ready", live_sha=self.new, sessions=200, policy=200, mcp=200)
        for name, value in dict(canonical_mcp_bearer="fixture", system_pause_state="", disarm_state="",
                                process_environment_value="canonical", prepare_packages="", wait_codex_socket=True,
                                package_resolution="ok", wait_release_ready=ready, wait_port=True,
                                running_release=self.old, http_status=200, mcp_status=200).items():
            stack.enter_context(patch.object(rollout, name, return_value=value))
        stack.enter_context(patch.object(rollout.Path, "home", return_value=self.root))
        stack.enter_context(patch.object(rollout, "systemd_daemon_reload", side_effect=self.reload_unit))
        stack.enter_context(patch.object(rollout, "restart", side_effect=self.restart))
        stack.enter_context(patch.object(self.runtime, "owner_identity", side_effect=lambda unit: (42, "123", self.running[0])))
        client = stack.enter_context(patch.object(http.client, "HTTPConnection")).return_value
        client.getresponse.side_effect = lambda: self.response(client.request.call_args)

    def thaw(self):
        for path, _, _ in os.walk(self.release):
            os.chmod(path, 0o700)

    def reload_unit(self):
        argv = tuple(self.exe.read_text().split("ExecStart=")[-1].strip().split())
        self.loaded = argv, self.env.read_text()
        return True

    def restart(self, command):
        self.running = self.loaded
        self.restarts.append(self.running[0][1])
        return subprocess.CompletedProcess(command, 0)

    def response(self, request):
        method, url = request.args[:2]
        self.assertEqual(method, "GET")
        self.assertEqual(request.kwargs["headers"]["Authorization"], "Bearer fixture")
        prefix = "/api/canonical-runtime-status?challenge="
        self.assertTrue(url.startswith(prefix))
        (node, entry), environment = self.running
        sha = pathlib.Path(entry).parents[1].name
        env = dict(line.removeprefix("Environment=").split("=", 1) for line in environment.splitlines()
                   if line.startswith("Environment="))
        pin = dict(self.pin, manifest=env["AGENT_HERDER_TS_RUNTIME_MANIFEST"],
                   manifest_sha256=env["AGENT_HERDER_TS_RUNTIME_MANIFEST_SHA256"], source_commit=sha)
        manifest, _, _ = self.runtime.readiness.runtime_tree(pin)
        self.assertEqual((node, entry), (manifest["node_binary"], manifest["root"] + "/index.js"))
        reply = Mock(status=503 if self.proof_error == "unavailable" and sha == self.new else 200)
        if self.proof_error == "stale" and sha == self.new:
            pin["manifest_sha256"] = self.pin["manifest_sha256"]
        reply.read.return_value = json.dumps(dict(version=1, kind="herder-canonical-runtime-status",
            challenge=url[len(prefix):], runtime=pin, process=dict(pid=42, start_ticks="123", node_binary=node, entry=entry))).encode()
        return reply

    def promote(self):
        return rollout._main(["--kind", "owner", "--fleet-dir", str(self.root), "--sha", self.new,
            "--previous-sha", self.old, "--unit", self.unit, "--port", "19091", "--restart-cmd", "mock-restart"],
            release_gate=Mock())

    def assert_previous(self):
        self.assertEqual((self.exe.read_bytes(), self.env.read_bytes(), self.config.read_bytes()), self.before)
        self.assertEqual(self.env.stat().st_mode & 0o777, 0o640)
        self.assertEqual((self.root / "current").resolve(), self.release / self.old)

    def rollback(self):
        rollout.restore_install(self.root, self.config, self.root / f"node-config-before-{self.new[:8]}.json",
            self.new, self.old, self.exe, self.exe.with_name(f"{self.exe.name}.rollback-{self.new}.json"), ["mock-restart"])

    def test_promote_binds_exact_scheduler_and_stored_snapshot_restores_both_dropins(self):
        published = self.root / f"ts-runtime-{self.new}.json"
        self.runtime.freeze(self.release / self.new, self.new, self.node, published)
        inode = published.stat().st_ino
        self.assertEqual(self.promote(), 0)
        self.assertEqual(published.stat().st_ino, inode)
        self.assertNotIn(self.pin["manifest"].encode(), self.env.read_bytes())
        self.assertIn(b"UnsetEnvironment=NODE_OPTIONS LD_PRELOAD\n# keep these bytes\n", self.env.read_bytes())
        self.assertEqual(self.env.stat().st_mode & 0o777, 0o640)
        self.rollback()
        self.assert_previous()

    def test_failed_runtime_proof_rolls_back_even_when_http_and_mcp_are_ready(self):
        self.proof_error = "unavailable"
        self.assertEqual(self.promote(), 1)
        self.assertEqual(self.restarts, [str(self.release / sha / "dist/index.js") for sha in (self.new, self.old)])
        self.assert_previous()

    def test_http_200_with_wrong_digest_cannot_accept_release(self):
        self.proof_error = "stale"
        self.assertEqual(self.promote(), 1)
        self.assert_previous()

    def test_failure_between_dropins_restores_first_without_reload_or_restart(self):
        replace = self.runtime.replace
        def interrupt(path, *args):
            if path == self.env:
                raise OSError("interrupted between writes")
            return replace(path, *args)
        with patch.object(self.runtime, "replace", side_effect=interrupt):
            self.assertEqual(self.promote(), 1)
        self.assert_previous()
        rollout.systemd_daemon_reload.assert_not_called()
        self.assertEqual(self.restarts, [])

    def test_rollback_refuses_foreign_edit_before_touching_other_selectors(self):
        self.assertEqual(self.promote(), 0)
        self.env.write_bytes(self.env.read_bytes() + b"# concurrent edit\n")
        installed = self.exe.read_bytes(), self.env.read_bytes(), self.config.read_bytes()
        with self.assertRaisesRegex(RuntimeError, "outside this rollout"):
            self.rollback()
        self.assertEqual((self.exe.read_bytes(), self.env.read_bytes(), self.config.read_bytes()), installed)
        self.assertEqual((self.root / "current").resolve(), self.release / self.new)
        self.assertEqual(len(self.restarts), 1)

    def test_foreign_manifest_at_candidate_destination_refuses_before_switch(self):
        output = self.root / f"ts-runtime-{self.new}.json"
        output.write_bytes(pathlib.Path(self.pin["manifest"]).read_bytes())
        output.chmod(0o400)
        self.assertEqual(self.promote(), 1)
        self.assert_previous()
        self.assertEqual(self.restarts, [])

    def test_legacy_snapshot_with_only_execstart_cannot_roll_back_a_pinned_unit(self):
        self.assertEqual(self.promote(), 0)
        snapshot = self.exe.with_name(f"{self.exe.name}.rollback-{self.new}.json")
        document = json.loads(snapshot.read_bytes())
        del document["canonicalRuntime"]
        snapshot.write_text(json.dumps(document))
        with self.assertRaisesRegex(RuntimeError, "paired drop-in snapshot"):
            self.rollback()
        self.assertEqual(self.restarts, [str(self.release / self.new / "dist/index.js")])
        self.assertEqual(json.loads(self.config.read_bytes())["sourceSha"], self.new)


if __name__ == "__main__":
    unittest.main()
