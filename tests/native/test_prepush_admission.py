"""Observe the standing integration entry point with a synthetic GitHub."""
import contextlib
import importlib.util
import io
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
    def __init__(self, configured=True, date="2999-01-01T00:00:00Z"):
        self.date = date
        self.configured = configured
        self.requests = []
        self.published = []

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
        if path == f"commits/{sha}":
            return {"commit": {"committer": {"date": self.date}}}
        assert path == f"commits/{sha}/status?per_page=100"
        n = int(sha[0])
        row = {1:("success", "PASSED "+CONFIG), 2:("error", "NOT_CHECKED "+CONFIG),
               3:("failure", "FAILED "+CONFIG), 5:("success", "PASSED "+"b"*40),
               6:("success", "PASSED "+CONFIG), 7:("error", "unknown error")}.get(n)
        return {"sha": "9"*40 if n == 6 else sha,
                "statuses":[{"context":CONTEXT,"state":row[0],"description":row[1]}] if row else []}

    def snapshot(self):
        return "base", "", None

    def certified(self, member, base):
        return False

    def publish(self, base, tip, group, rest, urgent=False):
        self.published.append(group)
        return True


class PrepushAdmissionTest(unittest.TestCase):
    def observe(self, gh, urgent=()):
        with (patch.object(queue, "queue_mode", return_value="check"),
              patch.object(queue, "GitHub", return_value=gh),
              contextlib.redirect_stdout(io.StringIO())):
            queue.main(["acme/demo", json.dumps([HEADS, urgent])])
        return gh.published

    def test_only_exact_pass_and_explicit_not_checked_join(self):
        gh = GitHub()
        self.assertEqual(self.observe(gh, [HEADS[2]]), [HEADS[:2]])
        self.assertEqual(sum(p.endswith("/status?per_page=100") for p in gh.requests), len(HEADS))

    def test_a_head_without_a_receipt_joins_as_not_checked_after_half_an_hour(self):
        gh = GitHub(date="2000-01-01T00:00:00Z")
        # 3 is red and 6 answers for another commit: they stay out.
        self.assertEqual(self.observe(gh), [[HEADS[n - 1] for n in (1, 2, 4, 5, 7)]])
        self.assertEqual(gh.unchecked, [2, 4, 5, 7])

    def test_the_grace_is_counted_from_the_head_commit(self):
        row = {"context": CONTEXT, "state": "failure", "description": "FAILED " + CONFIG}
        sha = "1" * 40
        none = {"sha": sha, "statuses": []}
        self.assertIsNone(queue.admission(CONFIG, sha, none, 1799))
        self.assertEqual(queue.admission(CONFIG, sha, none, 1800), "unchecked")
        self.assertIsNone(queue.admission(CONFIG, sha, {"sha": sha, "statuses": [row]}, 10**9))
        self.assertIsNone(queue.admission(CONFIG, sha, {"sha": sha, "statuses": [dict(row, state="pending")]}, 10**9))

    def test_unconfigured_repo_keeps_existing_behavior(self):
        gh = GitHub(configured=False)
        self.assertEqual(self.observe(gh), [HEADS])
        self.assertFalse(any(p.startswith("commits/") for p in gh.requests))

    def test_receipt_must_match_context_sha_state_and_config(self):
        sha = "1" * 40
        row = dict(context=CONTEXT, state="success", description="PASSED " + CONFIG)
        self.assertTrue(queue.accepts_prepush(CONFIG, sha, {"sha": sha, "statuses": [row]}))
        for mismatch in ({"context": "another check"}, {"state": "error"}, {"description": "PASSED"}):
            self.assertFalse(queue.accepts_prepush(CONFIG, sha, {"sha": sha, "statuses": [dict(row, **mismatch)]}))
        self.assertFalse(queue.accepts_prepush(CONFIG, sha, {"sha": "2" * 40, "statuses": [row]}))

if __name__ == "__main__":
    unittest.main()

