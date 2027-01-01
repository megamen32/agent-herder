"""A commit of main gets one full build: its own push. A manual run on main holds no machine."""
import re
from pathlib import Path

WORKFLOW = Path(__file__).resolve().parents[2] / ".github/workflows/fleet-session.yml"
NOT_BY_HAND_ON_MAIN = "(github.event_name != 'workflow_dispatch' || github.ref != 'refs/heads/main' || inputs.version)"


def jobs_without_guard(text: str) -> list:
    """Pure: jobs that a manual run on main would start. PR-only jobs never start there."""
    jobs = re.split(r"^  (?=[\w-]+:\n)", text.split("\njobs:\n", 1)[1], flags=re.M)[1:]
    conditions = {job.split(":", 1)[0]: re.search(r"^    if: (.+)$", job, re.M) for job in jobs}
    return [name for name, found in conditions.items()
            if not found or not (NOT_BY_HAND_ON_MAIN in found[1]
                                 or re.search(r"^(?:\$\{\{ )?github\.event_name == 'pull_request'( &&|$)", found[1]))]


def test_rule():
    text = "on: x\n\njobs:\n  a:\n    runs-on: u\n\n  b:\n    if: github.event_name != 'x'\n\n  c:\n    if: " \
        + NOT_BY_HAND_ON_MAIN + "\n\n  d:\n    if: github.event_name == 'pull_request' && y\n\n  e:\n    if: github.event_name == 'pull_request'\n"
    assert jobs_without_guard(text) == ["a", "b"]


def test_a_manual_run_on_main_starts_no_job():
    assert jobs_without_guard(WORKFLOW.read_text()) == []


def ancestors_only_for_pull_requests(text: str, name: str) -> list:
    """Pure: jobs that `name` waits for, directly or not, which never start outside a pull request."""
    jobs = re.split(r"^  (?=[\w-]+:\n)", text.split("\njobs:\n", 1)[1], flags=re.M)[1:]
    bodies = {job.split(":", 1)[0]: job for job in jobs}

    def needs(job):
        found = re.search(r"^    needs: \[?([^\]\n]+)", bodies[job], re.M)
        return [part.strip() for part in found[1].split(",")] if found else []

    pending, seen = needs(name), []
    while pending:
        job = pending.pop()
        if job not in seen:
            seen.append(job)
            pending += needs(job)
    only = r"^    if: (?:\$\{\{ )?github\.event_name == 'pull_request'( &&|$)"
    return sorted(job for job in seen if re.search(only, bodies[job], re.M))


def test_the_job_that_packs_the_release_waits_for_nothing_that_a_push_skips():
    # GitHub skips a job without a status function when any job before it was skipped:
    # main then has no release-binaries and no server can install it.
    assert ancestors_only_for_pull_requests(WORKFLOW.read_text(), "rust-core") == []
