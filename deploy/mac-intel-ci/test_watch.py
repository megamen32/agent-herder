from datetime import datetime, timezone
import unittest

from watch import age, candidate, offer, progress, FAILED, FALLBACK, PASSED, RUNNING, SENT


class WatchTests(unittest.TestCase):
    now = datetime(2026, 12, 31, 12, tzinfo=timezone.utc)
    fresh = "2026-12-31T11:59:30Z"
    old = "2026-12-31T11:57:30Z"

    def test_age(self):
        self.assertEqual(age(self.now, self.fresh), 30)

    def test_candidate(self):
        source, head = "a" * 40, "b" * 40
        run = dict(event="pull_request", head_repository={"id": 5}, head_sha=head, id=6, run_attempt=2)
        job = dict(name=f"Intel request 7 {source} true false", status="in_progress", started_at=self.fresh)
        pr = dict(number=7, state="open", merge_commit_sha=source,
                  head={"repo": {"id": 5}, "sha": head}, base={"repo": {"id": 5}})
        self.assertEqual(candidate(run, job, pr, 5, self.now),
                         dict(key="mac-intel/6/2", source=source, herder=True, watch=False))
        for bad_run, bad_job, bad_pr in (
            (dict(run, head_repository={"id": 9}), job, pr),
            (run, job, dict(pr, head={"repo": {"id": 9}, "sha": head})),
            (run, job, dict(pr, head={"repo": None, "sha": head})),
            (run, job, dict(pr, merge_commit_sha="c" * 40)),
            (run, job, dict(pr, head={"repo": {"id": 5}, "sha": source})),
            (run, dict(job, started_at=self.old), pr),
        ):
            self.assertIsNone(candidate(bad_run, bad_job, bad_pr, 5, self.now))

    def test_offer(self):
        ready = dict(status="online", busy=False, labels=[{"name": "herder-private-intel"}])
        for runner, active, expected in (
            (ready, False, True),
            (ready, True, False),
            (dict(ready, busy=True), False, False),
            (dict(ready, status="offline"), False, False),
            (dict(ready, labels=[]), False, False),
        ):
            self.assertEqual(offer([runner], active), expected)

    def test_progress(self):
        for state, conclusion, job, started, expected in (
            ("completed", "success", "completed", self.old, PASSED),
            ("completed", "failure", "completed", self.old, FAILED),
            ("completed", "cancelled", "completed", self.old, FALLBACK),
            ("in_progress", None, "in_progress", self.old, RUNNING),
            ("queued", None, "queued", self.fresh, SENT),
            ("queued", None, "queued", self.old, FALLBACK),
        ):
            run = dict(status=state, conclusion=conclusion, created_at=started)
            self.assertEqual(progress(run, [{"status": job}], self.now), expected)
