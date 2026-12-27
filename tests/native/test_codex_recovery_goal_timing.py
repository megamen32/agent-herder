import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "codex_recovery_stand", Path(__file__).with_name("codex_recovery_stand.py")
)
stand = importlib.util.module_from_spec(spec)
spec.loader.exec_module(stand)


class GoalTimingTest(unittest.TestCase):
    def setUp(self):
        self.active = {
            "threadId": "fixture-thread", "objective": "fixture response",
            "status": "active", "createdAt": 1798296508, "updatedAt": 1798296508,
        }
        self.blocked = dict(self.active, status="blocked")
        self.failed = {
            "id": "fixture-turn", "status": "failed",
            "startedAt": 1798296508, "completedAt": 1798296509,
        }

    def matches(self, active=None, blocked=None, failed=None):
        return stand.goal_blocked_by_failed_turn(
            "fixture-thread", "fixture-turn",
            self.active if active is None else active,
            self.blocked if blocked is None else blocked,
            self.failed if failed is None else failed,
        )

    def test_adjacent_second_and_same_second_are_valid(self):
        self.assertTrue(self.matches())
        self.assertTrue(self.matches(blocked=dict(self.blocked, updatedAt=1798296509)))

    def test_rejects_outside_turn_or_stale_update(self):
        for blocked, failed in (
            (self.blocked, dict(self.failed, startedAt=1798296509)),
            (dict(self.blocked, updatedAt=1798296510), self.failed),
            (dict(self.blocked, updatedAt=1798296507), self.failed),
        ):
            with self.subTest(blocked=blocked, failed=failed):
                self.assertFalse(self.matches(blocked=blocked, failed=failed))
        self.assertFalse(self.matches(
            active=dict(self.active, updatedAt=1798296509)
        ))

    def test_rejects_wrong_identity_or_status(self):
        for key, value in {
            "threadId": "other-thread", "objective": "other response",
            "createdAt": 1798296507, "status": "active",
        }.items():
            with self.subTest(key=key):
                self.assertFalse(self.matches(blocked=dict(self.blocked, **{key: value})))
        self.assertFalse(self.matches(active=dict(self.active, status="blocked")))
        self.assertFalse(self.matches(failed=dict(self.failed, id="other-turn")))
        self.assertFalse(self.matches(failed=dict(self.failed, status="completed")))

    def test_rejects_missing_or_non_integer_times(self):
        for value in (None, True, "1798296508"):
            with self.subTest(value=value):
                self.assertFalse(self.matches(blocked=dict(self.blocked, updatedAt=value)))
        blocked = dict(self.blocked)
        del blocked["updatedAt"]
        self.assertFalse(self.matches(blocked=blocked))


if __name__ == "__main__":
    unittest.main()
