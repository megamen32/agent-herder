"""Our own runner takes jobs of this repository only, whatever a pull request writes into its workflow files."""
import json
import os
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
OURS = "megamen32/agent-herder"


def allowed(tmp_path, event, head=None, repository=OURS, extra=None):
    payload = tmp_path / "event.json"
    payload.write_text(json.dumps({"pull_request": {"head": {"repo": head}}} if event == "pull_request" else {}))
    env = {"PATH": os.environ["PATH"], "GITHUB_REPOSITORY": repository, "GITHUB_EVENT_NAME": event,
           "GITHUB_EVENT_PATH": str(payload), **(extra or {})}
    return subprocess.run([ROOT / "deploy/ci-runner/guard.sh"], env=env, capture_output=True).returncode == 0


@pytest.mark.parametrize("event", ["push", "workflow_dispatch", "schedule"])
def test_own_events_run(tmp_path, event):
    assert allowed(tmp_path, event)


def test_a_pull_request_runs_only_from_a_branch_of_ours(tmp_path):
    assert allowed(tmp_path, "pull_request", {"full_name": OURS})
    assert not allowed(tmp_path, "pull_request", {"full_name": "stranger/agent-herder"})
    assert not allowed(tmp_path, "pull_request", None), "a deleted fork has no name"


def test_everything_else_is_refused(tmp_path):
    assert not allowed(tmp_path, "pull_request_target", {"full_name": OURS})
    assert not allowed(tmp_path, "workflow_run")
    assert not allowed(tmp_path, "push", repository="stranger/agent-herder")
    assert not allowed(tmp_path, "push", repository="stranger/x", extra={"OURS": "stranger/x"})


def test_a_missing_event_file_is_refused(tmp_path):
    assert not allowed(tmp_path, "pull_request", {"full_name": OURS}, extra={"GITHUB_EVENT_PATH": "/nonexistent"})


def test_only_the_light_jobs_can_leave_githubs_machines_and_a_fork_never():
    switched = {}
    for path in (ROOT / ".github/workflows").glob("*.yml"):
        for line in path.read_text().splitlines():
            assert "herder-ci" not in line and "self-hosted" not in line, line
            if "LIGHT_RUNNER" in line:
                assert "!github.event.pull_request.head.repo.fork && vars.LIGHT_RUNNER ||" in line, line
                switched[path.name] = switched.get(path.name, 0) + 1
    assert switched == {"arch-guard.yml": 1, "fleet-session.yml": 1}


def test_what_a_job_writes_stays_off_the_disk():
    values = (ROOT / "deploy/ci-runner/values.yaml").read_text()
    assert values.count("emptyDir:") == values.count("emptyDir: {medium: Memory") == 2
