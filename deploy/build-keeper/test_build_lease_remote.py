import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import build_lease_remote as remote

HERE = Path(__file__).resolve().parent


class Decisions(unittest.TestCase):
    def test_only_output_only_commands_with_known_arguments_and_environment(self):
        for tool, args in [("cargo", ["check", "--locked"]), ("cargo", ["test", "--lib"]),
                           ("go", ["test", "./..."]), ("pytest", [])]:
            with self.subTest(tool=tool, args=args):
                self.assertTrue(remote.portable(tool, args, {"HOME", "PATH"}))
        for tool, args, env in [("cargo", ["run"], {}), ("cargo", ["build"], {}),
                                ("cargo", ["check", "--manifest-path=elsewhere"], {}),
                                ("npm", ["test"], {}), ("npm", ["run", "build"], {}),
                                ("pytest", ["local_test.py"], {}),
                                ("python", [], {}), ("go", ["test"], {"GOFLAGS": "-tags custom"}),
                                ("go", ["test", "./..."], {"CGO_ENABLED": "0"}),
                                ("go", ["test", "./..."], {"CGO_CFLAGS": "-O2"}),
                                ("pytest", [], {"VIRTUAL_ENV": "/work/venv"})]:
            with self.subTest(tool=tool, args=args, env=env):
                self.assertFalse(remote.portable(tool, args, env))

    def test_neither_held_hosts_nor_origin_can_accept_a_job(self):
        for host in ("88", "server-44", "roomhacker-server-88.example", "SERVER-88",
                     "roomhacker-server-100.example", "-option", "two words"):
            with self.subTest(host=host):
                self.assertFalse(remote.worker_allowed(host, "roomhacker-server-100"))
        self.assertTrue(remote.worker_allowed("worker01", "roomhacker-server-100"))
        self.assertEqual(remote.candidates([
            {"ssh": "spare", "host": "worker01"},
            {"ssh": "other-alias", "host": "server-44"},
            {"ssh": "-F", "host": "worker02"},
        ], "server-100"), [{"ssh": "spare", "host": "worker01"}])

    def test_request_pins_protocol_platform_host_and_command(self):
        body = {"version": remote.PROTOCOL, "origin": "server-100", "arch": "x86_64", "host": "spare",
                "tool": "cargo", "args": ["check"], "project": "test", "sha": "a" * 40}
        self.assertTrue(remote.request_matches(body, "spare", "x86_64"))
        self.assertFalse(remote.request_matches(body, "spare", "aarch64"))
        self.assertFalse(remote.request_matches(body, "server-44", "x86_64"))
        for key, wrong in [("version", 0), ("args", ["run"]), ("project", "../escape"), ("sha", "--help")]:
            with self.subTest(key=key):
                self.assertFalse(remote.request_matches({**body, key: wrong}, "spare", "x86_64"))

    def test_source_must_be_clean_and_published(self):
        refs = "refs/remotes/origin/main"
        self.assertTrue(remote.checkout_eligible("", refs))
        self.assertFalse(remote.checkout_eligible("", ""))
        self.assertFalse(remote.checkout_eligible(" M src/lib.rs", refs))
        self.assertFalse(remote.checkout_eligible("?? input", refs))

    def test_admission_policy_is_pure_and_combines_observed_capacity_and_hold(self):
        tool = {"gb": 2, "cores": 2}
        allowed = remote.admission_allowed({}, "project cargo test", tool, 8,
                                           16, 16, [], None)
        self.assertTrue(allowed)
        self.assertFalse(remote.admission_allowed({}, "project cargo test", tool, 8,
                                                  1, 16, [], None))
        self.assertFalse(remote.admission_allowed({}, "project cargo test", tool, 8,
                                                  16, 16, [{"gb": 15, "cores": 1}], None))
        self.assertFalse(remote.admission_allowed({}, "project cargo test", tool, 8,
                                                  16, 16, [], "operator hold"))
        learned = {"project cargo test": [{"gb": 12, "cores": 1}]}
        self.assertFalse(remote.admission_allowed(learned, "project cargo test", tool, 8,
                                                  8, 16, [], None))

    def test_returned_codes_are_not_transport_or_admission_codes(self):
        self.assertEqual(remote.unit("a" * 32), f"build-lease-overflow-{'a' * 32}.service")
        for code in (0, 75, 255):
            self.assertEqual(remote.build_code({"state": "done", "code": code}), code)
        for receipt in ({"state": "pending", "code": 0}, {"state": "declined"},
                        {"state": "done", "code": True}, {"state": "done", "code": "0"}):
            self.assertIsNone(remote.build_code(receipt))

    def test_missing_submit_ack_looks_up_same_receipt_without_resubmitting(self):
        receipt = {"state": "declined"}
        with patch.object(remote, "exchange", return_value=receipt) as exchange:
            self.assertIsNone(remote.collect("spare", "a" * 32))
        exchange.assert_called_once_with("spare", "status", "a" * 32)


    def test_receipt_steps_do_not_need_io(self):
        for receipt, last_seen, now, observed, expected in [
            (None, 10, 10, False, ("poll", 10, None)),
            ({"state": "accepted"}, 10, 10, False, ("poll", 10, None)),
            ({"state": "pending"}, 10, 10, False, ("poll", 10, None)),
            ({"state": "pending"}, 10, 90, True, ("wait", 90, None)),
            (None, 90, 134, True, ("wait", 90, None)),  # transport failure
            (None, 90, 135, True, ("timeout", 90, None)),
            ({}, 90, 135, True, ("timeout", 90, None)),
            ({"state": "missing"}, 90, 134, True, ("wait", 90, None)),
            ({"state": "missing"}, 90, 135, True, ("timeout", 90, None)),
            ({"state": "accepted"}, 90, 134, True, ("wait", 90, None)),
            ({"state": "accepted"}, 90, 135, True, ("timeout", 90, None)),
            ({"state": "declined"}, 90, 135, True, ("declined", 90, None)),
            ({"state": "done", "code": 0}, 90, 135, True, ("download", 90, 0)),
            ({"state": "done", "code": 75}, 90, 135, True, ("download", 90, 75)),
            ({"state": "done", "code": True}, 90, 135, True, ("invalid", 90, None)),
            ({"state": "failed"}, 90, 135, True, ("invalid", 90, None)),
        ]:
            with self.subTest(receipt=receipt, now=now, observed=observed):
                self.assertEqual(remote.receipt_step(receipt, last_seen, now, observed), expected)

    def test_repeated_acceptance_without_a_live_receipt_is_bounded(self):
        job = "b" * 32
        now = 0
        calls = []
        sleeps = []

        def observe(alias, action, requested_job):
            nonlocal now
            calls.append((alias, action, requested_job))
            self.assertLess(len(calls), 60, "receipt polling never stopped")
            now += 1
            return {"state": "accepted"}

        def sleep(seconds):
            nonlocal now
            sleeps.append(seconds)
            now += seconds

        with patch.object(remote, "exchange", side_effect=observe), \
                patch.object(remote.time, "monotonic", side_effect=lambda: now), \
                patch.object(remote.time, "sleep", side_effect=sleep):
            with self.assertRaisesRegex(ValueError, "worker receipt not reachable"):
                remote.collect("spare", job, {"state": "accepted"})
        self.assertTrue(sleeps, "must not busy-poll an admission-only receipt")
        self.assertTrue(all(call == ("spare", "status", job) for call in calls))
        self.assertGreaterEqual(now, 45)

@unittest.skipUnless(sys.platform == "linux", "only Linux installs the build lease")
class OverflowIntegration(unittest.TestCase):
    def test_ordinary_command_overflows_and_reads_result_even_after_lost_submit_reply(self):
        with tempfile.TemporaryDirectory(prefix="build-overflow-") as tmp:
            root = Path(tmp)
            home, worker, commands, worker_bin = [root / name for name in ("client", "worker", "bin", "worker-bin")]
            project, bare, mirror = [root / name for name in ("project", "origin.git", "mirror.git")]
            for folder in (home, worker, commands, worker_bin, project):
                folder.mkdir()
            env = {"HOME": str(home), "PATH": f"{commands}:{os.environ['PATH']}",
                   "BUILD_LEASE_WAIT": "0", "BUILD_LEASE_MEMORY": "0", "BUILD_LEASE_IO": "0",
                   "BUILD_LEASE_BOOK": str(home / "leases/book.json"), "BUILD_LEASE_HERDER": "/nowhere"}

            def git(*args):
                subprocess.run(["git", *map(str, args)], check=True, env=env, cwd=project, capture_output=True)

            def config(owner, filename, data):
                path = owner / ".config/agent-herder" / filename
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(json.dumps(data))
                path.chmod(0o600)

            def exe(path, text):
                path.write_text(text)
                path.chmod(0o755)

            git("init", "--bare", bare)
            git("init", "-b", "main")
            (project / "committed.txt").write_text("exact published source\n")
            git("add", "committed.txt")
            git("-c", "user.name=Build Fixture", "-c", "user.email=build@example.invalid", "commit", "-m", "source")
            git("remote", "add", "origin", bare)
            git("push", "-u", "origin", "main")
            git("init", "--bare", mirror)
            git("-C", mirror, "remote", "add", "origin", bare)
            config(home, "build-lease-remotes.json", {
                "workers": [{"ssh": "fixture", "host": "other-linux"}],
                "projects": {str(project / ".git"): "fixture"},
            })
            config(worker, "build-lease-worker.json", {"mirrors": {"fixture": str(mirror)}})

            # Isolated transport/service stand-ins. They execute the real worker
            # entry points, mirror fetch, checkout, lease and receipt handling.
            runner = root / "worker-entry.py"
            runner.write_text(f"""
import os, sys
sys.path.insert(0, {str(HERE)!r})
import build_lease as lease
import build_lease_remote as remote
machine = os.uname()
os.uname = lambda: machine.__class__((machine.sysname, "other-linux", machine.release, machine.version, machine.machine))
lease.server = lambda: (64, 64, 0)
lease.os.cpu_count = lambda: 16
remote.cli(*sys.argv[1:])
""")
            exe(worker_bin / "systemd-run", f"""#!/bin/sh
case "$*" in *--scope*) exit 1 ;; esac
for last; do previous=$last_action; last_action=$last; done
exec {shlex.quote(sys.executable)} {shlex.quote(str(runner))} "$previous" "$last_action"
""")
            marker = root / "compiled"
            exe(worker_bin / "go", f"""#!/bin/sh
[ "$*" = "test ./..." ] || exit 99
cat committed.txt
printf 'worker stderr\n' >&2
printf 'once\n' >> {shlex.quote(str(marker))}
exit 75
""")
            exe(commands / "ssh", f"""#!{sys.executable}
import shlex, subprocess, sys
parts = shlex.split(sys.argv[-1])
action = parts[2]
assert sys.argv[-2] == "fixture"
p = subprocess.run([sys.executable, {str(runner)!r}, *parts[2:]],
                   input=sys.stdin.buffer.read(), stdout=subprocess.PIPE,
                   env={{"HOME": {str(worker)!r}, "PATH": {str(worker_bin)!r} + ":/usr/bin:/bin"}})
if action == "submit":  # Accepted by worker, reply lost between machines.
    sys.exit(255)
sys.stdout.buffer.write(p.stdout)
sys.exit(p.returncode)
""")
            (commands / "go").symlink_to(HERE / "build_lease.py")
            local = root / "local-bin"
            local.mkdir()
            exe(local / "go", "#!/bin/sh\necho 'must not run here' >&2\nexit 99\n")
            env["PATH"] = f"{commands}:{local}:{os.environ['PATH']}"

            done = subprocess.run(["go", "test", "./..."], cwd=project, env=env, timeout=30,
                                  capture_output=True, text=True)
            self.assertEqual(done.returncode, 75, done.stderr)
            self.assertEqual(done.stdout, "exact published source\n")
            self.assertIn("worker stderr", done.stderr)
            self.assertIn("other-linux returned exit code 75", done.stderr)
            self.assertNotIn("must not run here", done.stderr)
            self.assertEqual(marker.read_text(), "once\n")
            jobs = list((worker / ".local/state/build-lease/remote").iterdir())
            self.assertEqual(len(jobs), 1)
            self.assertEqual(list(jobs[0].glob("src-*")), [])
            self.assertEqual(json.loads((jobs[0] / "result.json").read_text()), {"state": "done", "code": 75})
            self.assertEqual(json.loads(Path(env["BUILD_LEASE_BOOK"]).read_text())["waiting"], [])

            # A local edit must not be silently replaced by the pushed revision.
            (project / "committed.txt").write_text("uncommitted source\n")
            dirty = subprocess.run(["go", "test", "./..."], cwd=project, env=env, timeout=30,
                                   capture_output=True, text=True)
            self.assertEqual(dirty.returncode, 75)
            self.assertIn("no room on this machine in time", dirty.stderr)
            self.assertEqual(marker.read_text(), "once\n")
