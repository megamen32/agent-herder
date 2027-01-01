"""Our own Intel Mac runner: who may run on it, what goes to it, and when GitHub takes the jobs back."""
import importlib.util
import json
import pathlib
import plistlib
import subprocess
import tempfile
import unittest
from datetime import datetime, timezone

ROOT = pathlib.Path(__file__).resolve().parents[2]
DEPLOY = ROOT / "deploy/mac-intel-ci"
OURS = "megamen32/agent-herder"


def load(name):
    spec = importlib.util.spec_from_file_location(name, DEPLOY / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


guard, watch = load("guard"), load("watch")
NOW = datetime(2026, 12, 31, 12, 0, tzinfo=timezone.utc)


def job(labels=("macos-15-intel",), status="queued", age=30):
    return {"status": status, "labels": list(labels), "created_at": "2026-12-31T11:30:00Z" if age == 30 else
            datetime.fromtimestamp(NOW.timestamp() - age * 60, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")}


def run(run_id=1, attempt=1, jobs=()):
    return {"id": run_id, "run_attempt": attempt, "created_at": "2026-12-31T11:30:00Z"}, list(jobs)


class Guard(unittest.TestCase):
    def test_our_own_events_run(self):
        for event in ("push", "schedule", "workflow_dispatch"):
            self.assertTrue(guard.allowed(event, OURS, {}), event)
        self.assertTrue(guard.allowed("pull_request", OURS, {"pull_request": {"head": {"repo": {"full_name": OURS}}}}))

    def test_a_fork_a_stranger_and_every_other_event_stay_out(self):
        fork = {"pull_request": {"head": {"repo": {"full_name": "stranger/agent-herder"}}}}
        self.assertFalse(guard.allowed("pull_request", OURS, fork))
        self.assertFalse(guard.allowed("pull_request", OURS, {"pull_request": {"head": {"repo": None}}}), "deleted fork")
        self.assertFalse(guard.allowed("pull_request", OURS, {}), "no payload")
        self.assertFalse(guard.allowed("push", "stranger/x", {}))
        for event in ("pull_request_target", "workflow_run", "issue_comment", ""):
            self.assertFalse(guard.allowed(event, OURS, {}), event)

    def test_the_hook_reads_the_event_of_the_job_and_refuses_without_it(self):
        with tempfile.TemporaryDirectory() as directory:
            event = pathlib.Path(directory) / "event.json"
            event.write_text(json.dumps({"pull_request": {"head": {"repo": {"full_name": "stranger/agent-herder"}}}}))
            base = {"GITHUB_REPOSITORY": OURS, "GITHUB_EVENT_PATH": str(event)}
            self.assertEqual(guard.main({**base, "GITHUB_EVENT_NAME": "pull_request"}), 1)
            self.assertEqual(guard.main({**base, "GITHUB_EVENT_NAME": "missing-file", "GITHUB_EVENT_PATH": "/nonexistent"}), 1)
            event.write_text(json.dumps({"pull_request": {"head": {"repo": {"full_name": OURS}}}}))
            self.assertEqual(guard.main({**base, "GITHUB_EVENT_NAME": "pull_request"}), 0)
        self.assertEqual(guard.main({"GITHUB_EVENT_NAME": "push", "GITHUB_REPOSITORY": OURS, "GITHUB_EVENT_PATH": "/nonexistent"}), 0)


class Watch(unittest.TestCase):
    def test_the_mac_is_named_while_it_is_there_and_its_queue_is_short(self):
        self.assertTrue(watch.decide("online", 0))
        self.assertTrue(watch.decide("busy", watch.MAX_WAITING))
        self.assertFalse(watch.decide("busy", watch.MAX_WAITING + 1), "its queue is long")
        for status in ("offline", None):
            self.assertFalse(watch.decide(status, 0), status)

    def test_only_a_job_that_waits_for_the_absent_mac_too_long_is_started_again(self):
        ours = ("self-hosted", "macOS", "X64", "mac-intel")
        self.assertEqual(watch.stuck([run(7, jobs=[job(ours, age=40)])], NOW, "offline"), [7])
        self.assertEqual(watch.stuck([run(7, jobs=[job(ours, age=40)])], NOW, None), [7])
        self.assertEqual(watch.stuck([run(7, jobs=[job(ours, age=40)])], NOW, "busy"), [], "the Mac is there, it is only busy")
        self.assertEqual(watch.stuck([run(7, jobs=[job(ours, age=3)])], NOW, "offline"), [], "not long enough")
        self.assertEqual(watch.stuck([run(7, 2, [job(ours, age=40)])], NOW, "offline"), [], "started again already")
        self.assertEqual(watch.stuck([run(7, jobs=[job(age=40), job(ours, "in_progress", 40)])], NOW, "offline"), [],
                         "GitHub's machine or already running")


class Files(unittest.TestCase):
    def test_only_the_intel_leg_of_our_own_pull_requests_goes_to_the_mac(self):
        mac = (ROOT / ".github/workflows/macos.yml").read_text()
        routing = (ROOT / ".github/workflows/routing.yml").read_text()
        line = next(line for line in mac.splitlines() if "vars.MAC_INTEL_RUNNER" in line)
        self.assertIn("matrix.target == 'x86_64-apple-darwin' &&", line)
        self.assertIn("github.event.pull_request.head.repo.full_name == github.repository", line)
        self.assertIn("runs-on: ${{ fromJSON(inputs.runner || toJSON(inputs.os)) }}", routing)
        self.assertIn("python3 -m unittest discover -s tests/native -p test_mac_runner_guard.py", routing)
        # The variable is read in one place only: nothing else can send a job to the Mac behind the fork condition.
        for path in (ROOT / ".github/workflows").glob("*.yml"):
            if path.name != "macos.yml":
                self.assertNotIn("MAC_INTEL_RUNNER", path.read_text(), path.name)
            if path.name not in ("routing.yml", "dev-rollout.yml", "project-ci.yml"):
                self.assertNotIn("self-hosted", path.read_text(), path.name)

    def test_the_launchd_jobs_start_nothing_with_a_window_and_are_valid(self):
        runner = plistlib.loads((DEPLOY / "com.agent-herder.mac-intel-ci.plist").read_bytes())
        env = runner["EnvironmentVariables"]
        self.assertEqual(runner["ProgramArguments"], ["@HOME@/herder-ci/runner/run.sh"])
        self.assertEqual(env["ACTIONS_RUNNER_HOOK_JOB_STARTED"], "@HOME@/herder-ci/guard-job.sh")
        self.assertEqual(env["CARGO_BUILD_JOBS"], "8")
        self.assertTrue(runner["KeepAlive"])
        self.assertGreater(runner["Nice"], 0)
        self.assertTrue(runner["LowPriorityIO"])
        for name in ("com.agent-herder.mac-intel-ci-clean",):
            plistlib.loads((DEPLOY / f"{name}.plist").read_bytes())

    def test_the_shell_scripts_parse(self):
        for name in ("install.sh", "register.sh", "clean-work.sh", "guard-job.sh"):
            subprocess.run(["bash", "-n", str(DEPLOY / name)], check=True)
