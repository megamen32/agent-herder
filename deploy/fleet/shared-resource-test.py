"""A rollout announces itself, and nothing about the announcement can stop it."""
from argparse import Namespace
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("shared_resource", ROOT / "deploy/fleet/shared_resource.py")
s = importlib.util.module_from_spec(spec)
spec.loader.exec_module(s)
UNIT = "agent-herder.service"
HOLDER = {"session_id": "claude-autopilot", "expires_at": 1798117800, "holder_info": {"purpose": "live run"}}
ADVICE = "herder-restart is taken by claude-autopilot until 16:10"


class Decisions(unittest.TestCase):
    def test_the_unit_names_the_resource(self):
        self.assertEqual(s.resource_for(UNIT), "herder-restart")
        self.assertEqual(s.resource_for("bezbrowser.service"), "bezbrowser-restart")

    def test_only_taking_is_announced_and_a_dead_script_is_recognisable(self):
        body = s.request("acquire", UNIT, pid=7, host="h", now=1, purpose="p")
        self.assertEqual((body["announce"], body["ttl"], body["info"]), (True, 900, {"purpose": "p", "host": "h", "pid": 7}))
        self.assertFalse(s.request("release", UNIT, pid=7, host="h", now=1)["announce"])

    def test_warnings(self):
        self.assertIsNone(s.warning(UNIT, {"status": "granted", "session_id": "me"}))
        self.assertIsNone(s.warning(UNIT, {"holder": None, "queue": []}))
        self.assertEqual(s.warning(UNIT, {"status": "queued", "held_by": HOLDER, "advice": ADVICE}), ADVICE)
        # A binary from before the advice existed, in a rollback.
        for answer in ({"status": "queued", "held_by": HOLDER}, {"holder": HOLDER, "queue": []}):
            self.assertIn("does not stop", s.warning(UNIT, answer))
        for broken in (None, [], {"error": "invalid_request"}, {"lease": "unavailable_proceeding"}):
            self.assertIn("going on", s.warning(UNIT, broken))


class Rollout(unittest.TestCase):
    """The outer boundary: a real child process in place of herder-http."""

    def run_with(self, script, body=lambda: None):
        with tempfile.TemporaryDirectory() as tmp:
            catalog = Path(tmp)
            release = catalog / "releases" / ("b" * 40)
            release.mkdir(parents=True)
            if script is not None:
                binary = release / "herder-http"
                binary.write_text("#!/bin/sh\ncat >> " + str(catalog / "asked") + "\necho >> " + str(catalog / "asked") + "\n" + script)
                binary.chmod(0o700)
            args = Namespace(unit=UNIT, sha="b" * 40, previous_sha="a" * 40, rollback=False, fleet_dir=catalog)
            seen = io.StringIO()
            with contextlib.redirect_stderr(seen):
                try:
                    with s.occupied(catalog, args):
                        body()
                finally:
                    asked = catalog / "asked"
                    self.actions = [json.loads(l)["action"] for l in asked.read_text().splitlines()] if asked.exists() else []
                    self.plan = s.planned(args)
            return seen.getvalue()

    def test_the_rollout_runs_whatever_the_resource_says(self):
        held = "echo '" + json.dumps({"status": "queued", "held_by": HOLDER, "advice": ADVICE}) + "'"
        for name, script, said in (("taken", held, "claude-autopilot"), ("no binary", None, "unknown"),
                                   ("old binary", "exit 1", "unknown"), ("garbage", "echo nonsense", "unknown"),
                                   ("endless ttl", held.replace("1798117800", "18446744073709551615").replace("advice", "x"), "taken"),
                                   ("odd holder", """echo '{"status":"queued","advice":["x"],"held_by":{"holder_info":"x","expires_at":"x"}}'""", "taken"),
                                   ("broken files", "echo '{\"lease\":\"unavailable_proceeding\"}'", "unknown")):
            with self.subTest(name):
                ran = []
                self.assertIn(said, self.run_with(script, lambda: ran.append(1)))
                self.assertEqual(ran, [1])

    def test_a_silent_herder_costs_seconds(self):
        old, s.TIMEOUT_S = s.TIMEOUT_S, 0.2
        try:
            ran = []
            self.assertIn("unknown", self.run_with("exec sleep 30", lambda: ran.append(1)))
            self.assertEqual(ran, [1])
        finally:
            s.TIMEOUT_S = old

    def test_the_resource_is_freed_after_success_and_after_a_failed_rollout(self):
        free = "echo '{\"status\":\"granted\"}'"
        self.assertEqual(self.run_with(free), "")
        self.assertEqual(self.actions, ["acquire", "release", "cancel"])
        self.assertEqual(self.plan, {})
        with self.assertRaisesRegex(ValueError, "rollback"):
            self.run_with(free, lambda: (_ for _ in ()).throw(ValueError("rollback")))
        self.assertEqual(self.actions, ["acquire", "release", "cancel"])

    @unittest.skipUnless(os.environ.get("HERDER_HTTP_BIN"), "needs a built herder-http")
    def test_the_real_binary_takes_announces_and_frees(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            release = root / "releases" / ("b" * 40)
            release.mkdir(parents=True)
            (release / "herder-http").symlink_to(os.environ["HERDER_HTTP_BIN"])
            os.environ.update(HERDER_LEASE_DIR=str(root / "leases"), AGENT_HERDER_CHANNEL_DIR=str(root / "mail"))
            args = Namespace(unit=UNIT, sha="b" * 40, previous_sha="a" * 40, rollback=False, fleet_dir=root)
            lease, topic = root / "leases/herder-restart.lease", root / "mail/topics/agents.jsonl"
            with s.occupied(root, args):
                self.assertIn(f"rollout-{UNIT}-{os.getpid()}", lease.read_text())
                self.assertIn("выкат agent-herder.service aaaaaaaa → bbbbbbbb; вернуть: herder-rollout back", topic.read_text())
                self.assertIn("rollout-", s.planned(args)["occupied"])
            self.assertEqual(lease.read_text(), "")
            self.assertEqual(s.planned(args), {})


if __name__ == "__main__":
    unittest.main()
