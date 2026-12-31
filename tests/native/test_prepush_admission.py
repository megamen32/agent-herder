"""Observe the standing integration entry point with a synthetic GitHub."""
import importlib.util
import json
from pathlib import Path
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("standing_integration",
    Path(__file__).parents[2] / "scripts/standing-integration.py")
queue = importlib.util.module_from_spec(spec)
spec.loader.exec_module(queue)

CONFIG = "a"*40
HEADS = [[n, str(n)*40] for n in range(1, 8)]
CONTEXT = "herder / local prepush"

class GitHub:
    def __init__(self, configured=True):
        self.configured = configured
        self.requests = []

    def api(self, path, *args):
        self.requests.append(path)
        assert not args, "no status write"
        if path.startswith("actions/workflows/"):
            return {"state":"active"}
        if path == "contents/.herder-prepush.json?ref=main":
            if not self.configured:
                raise queue.CommandError("HTTP 404")
            return {"type":"file", "sha":CONFIG}
        sha = path.split("/")[1]
        assert path == f"commits/{sha}/status?per_page=100"
        n = int(sha[0])
        row = {1:("success", "PASSED "+CONFIG), 2:("error", "NOT_CHECKED "+CONFIG),
               3:("failure", "FAILED "+CONFIG), 5:("success", "PASSED "+"b"*40),
               6:("success", "PASSED "+CONFIG), 7:("error", "unknown error")}.get(n)
        return {"sha": "9"*40 if n == 6 else sha,
                "statuses":[{"context":CONTEXT,"state":row[0],"description":row[1]}] if row else []}

class PrepushAdmissionTest(unittest.TestCase):
    def observe(self, gh):
        with patch.object(queue, "queue_mode", return_value="check"), \
             patch.object(queue, "GitHub", return_value=gh), \
             patch.object(queue, "tick", return_value="synthetic") as tick:
            queue.main(["acme/demo", json.dumps([HEADS, HEADS])])
            return tick.call_args.args[2:]

    def test_only_exact_pass_and_explicit_not_checked_join(self):
        gh = GitHub()
        self.assertEqual(self.observe(gh), (HEADS[:2], HEADS[:2]))
        self.assertEqual(sum(p.startswith("commits/") for p in gh.requests), len(HEADS))

    def test_unconfigured_repo_keeps_existing_behavior(self):
        gh = GitHub(configured=False)
        self.assertEqual(self.observe(gh), (HEADS, HEADS))
        self.assertFalse(any(p.startswith("commits/") for p in gh.requests))

if __name__ == "__main__":
    unittest.main()

