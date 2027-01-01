"""A unit that is gone must not leave the rollout waiting for an answer.

The states below are the ones systemd reported in the three rollouts that stopped with
unit_not_stoppable / input_required although no process was left: f078cf2f (slow stop under
IO), efd1176b (auto-restart after the stop timeout) and 253cecf4 (failed, Result=timeout)."""
import importlib.util
from pathlib import Path
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[2]


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


check = load("check_rust_http_settle", "deploy/fleet/check-rust-http.py")
rollout = load("rollout_rust_http_settle", "deploy/fleet/rollout-rust-http.py")

BASE = {"LoadState": "loaded", "TriggeredBy": "", "ControlGroup": "", "MainPID": "0", "Result": "success"}
GROUP = "/user.slice/user-1000.slice/user@1000.service/app.slice/agent-herder.service"


def state(**fields):
    return {**BASE, **fields}


SLOW_STOP = state(ActiveState="deactivating", SubState="stop-sigterm", MainPID="4242", ControlGroup=GROUP)
KILL_WAIT = state(ActiveState="deactivating", SubState="stop-sigkill", MainPID="4242", ControlGroup=GROUP)
AUTO_RESTART = state(ActiveState="activating", SubState="auto-restart", Result="timeout")
FAILED_TIMEOUT = state(ActiveState="failed", SubState="failed", Result="timeout")
STOPPED = state(ActiveState="inactive", SubState="dead")
RUNNING = state(ActiveState="active", SubState="running", MainPID="4242", ControlGroup=GROUP)


class Clock:
    def __init__(self):
        self.now = 0.0

    def sleep(self, seconds):
        self.now += seconds

    def __call__(self):
        return self.now


def settle(statuses, limit=240):
    clock, commands, queue = Clock(), [], list(statuses)

    def poll():
        return queue.pop(0) if len(queue) > 1 else queue[0]

    check.settle_stop(poll, commands.append, clock.sleep, clock, "herder.service", limit)
    return clock, commands


class StopVerdict(unittest.TestCase):
    def test_verdict_for_each_recorded_state(self):
        for name, status, verdict in [
            ("slow stop, process still exiting", SLOW_STOP, "wait"),
            ("SIGKILL sent, process not gone yet", KILL_WAIT, "wait"),
            ("main pid left but the unit still runs", state(ActiveState="active", SubState="running"), "refuse"),
            ("systemd auto-restart after the timeout", AUTO_RESTART, "stop_again"),
            ("failed with Result=timeout and no process", FAILED_TIMEOUT, "reset_failed"),
            ("stopped", STOPPED, "settled"),
            ("running", RUNNING, "refuse"),
            ("failed but a process is still there", state(ActiveState="failed", MainPID="9", ControlGroup=GROUP), "wait"),
        ]:
            with self.subTest(name):
                self.assertEqual(check.stop_verdict(status), verdict)

    def test_wait_limit_exceeds_the_stop_timeout_with_margin(self):
        self.assertEqual(check.stop_wait_limit(30), 240)
        self.assertEqual(check.stop_wait_limit(90), 270)
        self.assertEqual(check.stop_wait_limit(1000), 300)
        self.assertEqual(check.stop_wait_limit(None), 240)  # a thread in an uninterruptible fsync outlives SIGKILL


class SettleStop(unittest.TestCase):
    def test_slow_stop_is_awaited_without_any_command(self):
        clock, commands = settle([SLOW_STOP, SLOW_STOP, KILL_WAIT, STOPPED])
        self.assertEqual(commands, [])
        self.assertGreater(clock.now, 0)

    def test_failed_unit_without_process_is_reset_once(self):
        _, commands = settle([FAILED_TIMEOUT, STOPPED])
        self.assertEqual(commands, [["systemctl", "--user", "reset-failed", "herder.service"]])

    def test_auto_restart_is_cancelled_with_a_second_stop(self):
        _, commands = settle([AUTO_RESTART, STOPPED])
        self.assertEqual(commands, [["systemctl", "--user", "stop", "herder.service"]])

    def test_a_process_that_never_leaves_keeps_the_old_refusal(self):
        clock, commands = Clock(), []
        with self.assertRaisesRegex(ValueError, "unit_not_stoppable"):
            check.settle_stop(lambda: SLOW_STOP, commands.append, clock.sleep, clock, "herder.service", 240)
        self.assertEqual(commands, [])
        self.assertGreaterEqual(clock.now, 240)

    def test_endless_restart_loop_is_bounded(self):
        clock, commands = Clock(), []
        with self.assertRaisesRegex(ValueError, "unit_not_stoppable"):
            check.settle_stop(lambda: AUTO_RESTART, commands.append, clock.sleep, clock, "herder.service", 240)
        self.assertLessEqual(len(commands), 5)


class ConfirmUnitStopped(unittest.TestCase):
    def test_failed_after_stop_is_reset_and_readback_inactive(self):
        import tempfile
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "cgroup.controllers").touch()

            def show(fields):
                return Mock(stdout="".join(f"{key}={value}\n" for key, value in fields.items()))

            with patch.object(rollout.subprocess, "run", side_effect=[
                show(FAILED_TIMEOUT), Mock(), show(STOPPED), show(STOPPED),
            ]) as systemctl, patch.dict(rollout.CHECK["SETTLE_CLOCK"], {"sleep": lambda seconds: None}):
                rollout.confirm_unit_stopped("herder.service", "", root)
            calls = [call.args[0] for call in systemctl.call_args_list]
            self.assertIn(["systemctl", "--user", "reset-failed", "herder.service"], calls)

    def test_processes_killed_a_moment_ago_are_awaited(self):
        """28.12: systemd called the unit stopped while the kernel was still removing its killed
        children; the rollout gave up in the same second and left herder down."""
        import tempfile
        for leaves_after, stopped in [(6, True), (10**6, False)]:
            with self.subTest(stopped=stopped), tempfile.TemporaryDirectory() as directory:
                events, clock = Path(directory) / "herder.service/cgroup.events", Clock()
                events.parent.mkdir()
                events.write_text("populated 1\nfrozen 0\n")

                def sleep(seconds):
                    clock.sleep(seconds)
                    if clock.now >= leaves_after:
                        events.write_text("populated 0\nfrozen 0\n")

                with patch.dict(check.SETTLE_CLOCK, {"sleep": sleep, "now": clock}):
                    if stopped:
                        check.confirm_quiescence({"/herder.service"}, Path(directory), ())
                    else:
                        with self.assertRaisesRegex(ValueError, "unit_not_stoppable"):
                            check.confirm_quiescence({"/herder.service"}, Path(directory), ())
                self.assertEqual(clock.now < check.GROUP_WAIT_S, stopped)

    def test_a_process_of_another_user_does_not_hold_the_group(self):
        """01.01: a root kubectl stayed in the unit's group. The user's systemd cannot kill it,
        so waiting for it is pointless; the rollout gave up and left herder down."""
        import tempfile
        for owners, quiet in [([0], True), ([0, 0], True), ([1000], False), ([0, 1000], False)]:
            with self.subTest(owners=owners), tempfile.TemporaryDirectory() as directory:
                group = Path(directory) / "herder.service"
                (group / "child").mkdir(parents=True)
                (group / "cgroup.events").write_text("populated 1\nfrozen 0\n")
                (group / "cgroup.procs").write_text("")
                (group / "child" / "cgroup.procs").write_text("".join(f"{100 + i}\n" for i in range(len(owners))))
                clock = Clock()
                with patch.dict(check.SETTLE_CLOCK, {"sleep": clock.sleep, "now": clock}), \
                        patch.dict(check.PROCESS_OWNER, {"own": lambda: 1000, "of": lambda pid: owners[pid - 100]}):
                    if quiet:
                        check.confirm_quiescence({"/herder.service"}, Path(directory), ())
                    else:
                        with self.assertRaisesRegex(ValueError, "unit_not_stoppable"):
                            check.confirm_quiescence({"/herder.service"}, Path(directory), ())


class OnlyForeign(unittest.TestCase):
    def test_only_processes_of_other_users_are_foreign(self):
        for owners, foreign in [([], False), ([0], True), ([0, 33], True), ([1000], False), ([0, 1000], False), ([None], False)]:
            with self.subTest(owners=owners):
                self.assertEqual(check.only_foreign(owners, 1000), foreign)


if __name__ == "__main__":
    unittest.main()
