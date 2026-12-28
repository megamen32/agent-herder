import importlib.util
import json
from argparse import Namespace
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("post_rollout_check", ROOT / "deploy/fleet/post_rollout_check.py")
c = importlib.util.module_from_spec(spec)
spec.loader.exec_module(c)


def s(t, ok, restarted=False):
    return {"t": t, "ok": ok, "restarted": restarted}


class Evaluate(unittest.TestCase):
    def test_waits_while_not_ready_inside_the_window(self):
        self.assertEqual(c.evaluate([s(0, False), s(5, False)])[0], "wait")

    def test_never_ready_rolls_back_only_after_the_window(self):
        self.assertEqual(c.evaluate([s(0, False), s(299, False)])[0], "wait")
        self.assertEqual(c.evaluate([s(0, False), s(300, False)]), ("rollback", "not_ready_within_window"))

    def test_healthy_needs_soak_and_a_good_streak(self):
        good = [s(t, True) for t in range(0, 121, 5)]
        self.assertEqual(c.evaluate(good), ("healthy", "ok"))
        self.assertEqual(c.evaluate([s(t, True) for t in range(0, 30, 5)])[0], "wait")

    def test_a_late_start_is_not_a_failure(self):
        late = [s(t, False) for t in range(0, 200, 5)] + [s(t, True) for t in range(200, 235, 5)]
        self.assertEqual(c.evaluate(late), ("healthy", "ok"))
        self.assertEqual(c.evaluate(late[:42])[0], "wait")

    def test_hang_after_ready_rolls_back_before_the_window_ends(self):
        run = [s(0, True), s(5, True)] + [s(10 + 5 * i, False) for i in range(6)]
        self.assertEqual(c.evaluate(run), ("rollback", "hang_after_ready"))

    def test_a_restart_under_us_rolls_back_at_once(self):
        self.assertEqual(c.evaluate([s(0, True), s(5, False, True)]), ("rollback", "service_restarted"))

    def test_empty_samples_wait(self):
        self.assertEqual(c.evaluate([])[0], "wait")


class Observe(unittest.TestCase):
    def test_observe_samples_until_final_without_real_sleep(self):
        clock = {"t": 0.0}
        slept = []
        def take():
            return {"t": clock["t"], "ok": True, "restarted": False}
        def sleep(x):
            slept.append(x); clock["t"] += x
        verdict, reason, samples = c.observe(take, sleep=sleep)
        self.assertEqual((verdict, reason), ("healthy", "ok"))
        self.assertGreaterEqual(samples[-1]["t"] - samples[0]["t"], c.SOAK_S)


class Guard(unittest.TestCase):
    def args(self, tmp):
        return Namespace(rollback=False, same_revision_config=False, fleet_dir=Path(tmp), sha="b" * 40,
                         previous_sha="a" * 40, unit="u.service", port=1, public_origin=None,
                         chatgpt_runner=None, expect_missing=[])

    def run_guard(self, tmp, generation, mcp, rolled):
        clock = {"t": 0.0}
        def sleep(x): clock["t"] += x
        c.health_ok = lambda port, timeout=3.0: mcp
        return c.guard({"state": "completed", "pid": 7, "invocation": "i"}, self.args(tmp), rolled,
                       lambda *a: mcp, lambda unit, binary: generation, sleep=sleep, now=lambda: clock["t"])

    def test_healthy_keeps_the_release(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = self.run_guard(tmp, (7, "i"), True, lambda a: self.fail("no rollback"))
            self.assertEqual(out["post_check"]["state"], "healthy")

    def test_failed_check_rolls_back_to_the_previous_sha_and_writes_the_reason(self):
        calls = []
        with tempfile.TemporaryDirectory() as tmp:
            def rolled(a):
                calls.append((a.rollback, a.sha, a.previous_sha)); return {"state": "completed", "pid": 9}
            with self.assertRaisesRegex(RuntimeError, "post_rollout_check_rolled_back"):
                self.run_guard(tmp, None, False, rolled)
            self.assertEqual(calls, [(True, "a" * 40, "b" * 40)])
            record = json.loads((Path(tmp) / "ci-receipts" / f"{'b' * 40}.post-check.json").read_text())
            self.assertEqual(record["reason"], "not_ready_within_window")

    def test_a_broken_check_warns_and_keeps_the_release(self):
        with tempfile.TemporaryDirectory() as tmp:
            args = self.args(tmp)
            def boom(unit, binary): raise OSError("systemctl gone")
            out = c.guard({"state": "completed", "pid": 7, "invocation": "i"}, args, lambda a: {}, lambda *x: True, boom)
            self.assertEqual(out["post_check"]["state"], "check_failed")

    def test_rollbacks_and_other_states_are_untouched(self):
        with tempfile.TemporaryDirectory() as tmp:
            args = self.args(tmp); args.rollback = True
            r = {"state": "completed", "pid": 1, "invocation": "i"}
            self.assertEqual(c.guard(r, args, None, None, None), r)
            self.assertEqual(c.guard({"state": "planned"}, self.args(tmp), None, None, None), {"state": "planned"})


if __name__ == "__main__":
    unittest.main()
