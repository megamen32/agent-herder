import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("auto_dev_rollout", ROOT / "deploy/fleet/auto-dev-rollout.py")
MODULE = importlib.util.module_from_spec(SPEC)
assert SPEC and SPEC.loader
SPEC.loader.exec_module(MODULE)

NEW = "a" * 40
OLD = "b" * 40
THIRD = "c" * 40

# Each fake command owns only its target's temporary state and event journal.
# It prints the same read-only revision receipt as an operator's real probe.
FAKE = r'''
import json, sys
from pathlib import Path
p = Path(sys.argv[1])
action = sys.argv[2]
expected = sys.argv[3] if len(sys.argv) > 3 else None
state = json.loads(p.read_text())
state["events"].append([action, expected])
mode = state["mode"]
rc = 0
if action == "observe":
    print(json.dumps({"revision": state["current"]}))
elif action == "verify":
    unhealthy = ((mode in ("health_failure", "rollback_wrong", "rollback_failed", "rollback_unhealthy", "race_third")
                  and expected == "a" * 40)
                 or (mode == "prior_unhealthy" and expected == "b" * 40)
                 or (mode == "rollback_unhealthy" and bool(state.get("restored"))))
    rc = int(state["current"] != expected or unhealthy)
    print(json.dumps({"revision": state["current"]}))
elif action == "promote":
    if mode == "fail_before":
        rc = 1
    elif mode == "third":
        state["current"] = "c" * 40
        rc = 1
    elif mode == "unknown_after":
        state["current"] = None
        rc = 1
    else:
        state["current"] = expected
        rc = int(mode == "promote_fail_after")
elif action == "rollback":
    # Simulate another actor replacing this target after the wrapper's
    # read-only observation, but before its guarded rollback starts.
    if mode == "race_third":
        state["current"] = "c" * 40
    if state["current"] != expected:
        rc = 1
    elif mode == "rollback_wrong":
        state["current"] = "c" * 40
    elif mode == "rollback_failed":
        rc = 1
    else:
        state["current"] = state["previous"]
        state["restored"] = True
else:
    raise AssertionError(action)
p.write_text(json.dumps(state))
sys.exit(rc)
'''


def target(root, name, mode="", current=OLD):
    path = root / f"{name}.json"
    path.write_text(json.dumps({"current": current, "previous": current,
                                "mode": mode, "events": []}))
    command = [sys.executable, "-c", FAKE, str(path)]
    return ({"name": name, "observe": [*command, "observe"],
             "promote": [*command, "promote", "{sha}"],
             "verify": [*command, "verify", "{sha}"],
             "rollback": [*command, "rollback", "{sha}"]}, path)


def deploy(root, targets):
    config = root / "targets.json"
    config.write_text(json.dumps({"targets": targets}))
    code = MODULE.rollout(config, NEW, root / "receipts")
    receipt = json.loads((root / "receipts" / f"{NEW}.json").read_text())
    return code, receipt


def events(path):
    return [action for action, _ in json.loads(path.read_text())["events"]]


class AutoDevRolloutTests(unittest.TestCase):
    def test_pure_revision_and_recovery_decisions(self):
        for result, expected in (
            ({"returncode": 0, "stdout": json.dumps({"revision": OLD})}, OLD),
            ({"returncode": 1, "stdout": json.dumps({"revision": OLD})}, None),
            ({"returncode": 0, "stdout": "not a receipt"}, None),
            ({"returncode": 0, "stdout": json.dumps({"revision": "partial"})}, None),
            ({"returncode": 0, "stdout": json.dumps({"revision": None})}, None),
            ({}, None),
        ):
            self.assertEqual(MODULE.observed_revision(result), expected)
        for observed, action in (
            (OLD, "verify_previous"),
            (NEW, "rollback"),
            (THIRD, "not_attempted"),
            (None, "not_attempted"),
        ):
            self.assertEqual(MODULE.recovery_action(OLD, NEW, observed), action)

    def test_failed_target_rolls_back_and_batch_receipt_keeps_both_targets(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            good, good_path = target(root, "good")
            bad, bad_path = target(root, "bad", "health_failure")
            code, receipt = deploy(root, [bad, good])
            self.assertEqual(code, 1)
            self.assertEqual(receipt["state"], "failed")
            self.assertEqual([item["state"] for item in receipt["targets"]], ["failed", "completed"])
            failed, passed = receipt["targets"]
            self.assertEqual(failed["previousRevision"], OLD)
            self.assertEqual(failed["rollbackState"], "completed")
            self.assertEqual(failed["runningRevision"], OLD)
            self.assertEqual(failed["rollbackVerify"]["revision"], OLD)
            self.assertEqual(passed["runningRevision"], NEW)
            self.assertEqual(events(good_path), ["observe", "verify", "promote", "verify"])
            self.assertEqual(events(bad_path), ["observe", "verify", "promote", "verify",
                                               "observe", "rollback", "observe", "verify"])
            self.assertEqual(json.loads(bad_path.read_text())["current"], OLD)

    def test_unknown_or_unhealthy_previous_never_promotes_but_other_target_does(self):
        for mode, current in (("", None), ("prior_unhealthy", OLD)):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as raw:
                root = Path(raw)
                bad, bad_path = target(root, "bad", mode, current)
                good, good_path = target(root, "good")
                code, receipt = deploy(root, [bad, good])
                self.assertEqual(code, 1)
                self.assertEqual([item["state"] for item in receipt["targets"]], ["failed", "completed"])
                self.assertNotIn("promote", events(bad_path))
                self.assertNotIn("rollback", events(bad_path))
                self.assertIn("promote", events(good_path))

    def test_failed_promote_keeps_previous_or_refuses_to_touch_an_unowned_revision(self):
        cases = (("fail_before", "not_needed", OLD, True),
                 ("third", "not_attempted", THIRD, False),
                 ("unknown_after", "not_attempted", None, False),
                 ("promote_fail_after", "completed", OLD, True))
        for mode, rollback_state, final_revision, verified in cases:
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as raw:
                root = Path(raw)
                item, path = target(root, "target", mode)
                code, receipt = deploy(root, [item])
                self.assertEqual(code, 1)
                failed = receipt["targets"][0]
                self.assertEqual(failed["rollbackState"], rollback_state)
                self.assertEqual(json.loads(path.read_text())["current"], final_revision)
                self.assertEqual("rollback" in events(path), mode == "promote_fail_after")
                self.assertEqual(failed.get("runningRevision") == OLD, verified)

    def test_rollback_exit_zero_is_not_restore_proof(self):
        for mode in ("rollback_wrong", "rollback_failed", "rollback_unhealthy", "race_third"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as raw:
                root = Path(raw)
                item, path = target(root, "target", mode)
                code, receipt = deploy(root, [item])
                self.assertEqual(code, 1)
                failed = receipt["targets"][0]
                self.assertEqual(failed["rollbackState"], "failed")
                self.assertNotEqual(failed.get("runningRevision"), OLD)
                self.assertIn("rollback", events(path))
                self.assertEqual(events(path).count("observe"), 3)
                if mode == "race_third":
                    self.assertEqual(json.loads(path.read_text())["current"], THIRD)
                    self.assertIn(["rollback", NEW], json.loads(path.read_text())["events"])

    def test_rollback_without_candidate_fence_is_rejected_before_promote(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            item, path = target(root, "target")
            item["rollback"].remove("{sha}")
            with self.assertRaisesRegex(ValueError, "rollback"):
                deploy(root, [item])
            self.assertEqual(events(path), [])

    def test_old_config_without_observe_fails_before_any_promote(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            good, good_path = target(root, "good")
            bad, bad_path = target(root, "bad")
            del bad["observe"]
            with self.assertRaisesRegex(ValueError, "observe"):
                deploy(root, [good, bad])
            self.assertEqual(events(good_path), [])
            self.assertEqual(events(bad_path), [])


if __name__ == "__main__":
    unittest.main()
