"""Our own runner takes jobs of this repository only, whatever a pull request writes into its workflow files."""
import json
import os
import re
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


def test_only_the_rust_jobs_can_leave_githubs_machines():
    for path in (ROOT / ".github/workflows").glob("*.yml"):
        for line in re.findall(r"runs-on: (.+)", path.read_text()):
            if "RUST_RUNNER" in line:
                assert path.name == "fleet-session.yml"
                assert "head.repo.fork" in line and re.search(r"\|\| 'ubuntu-2[24]\.04' }}$", line), line
            else:
                assert "herder-ci" not in line and "self-hosted" not in line, line
