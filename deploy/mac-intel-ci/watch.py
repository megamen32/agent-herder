#!/usr/bin/env python3
"""Keeps the repository variable MAC_INTEL_RUNNER in step with our Intel Mac runner.

Runs every two minutes on server-100 as a systemd user timer (watch.timer), with the gh login of the owner:
the variable names the Mac while it is online and less than three Intel jobs wait for it; absent, GitHub's
machines take them as before. A job that was already waiting for the Mac when it went away is cancelled and
the run started again, once, so that it goes to GitHub too. deploy/mac-intel-ci/README.md
"""
from datetime import datetime, timezone
import json
import subprocess
import time

REPOSITORY = "megamen32/agent-herder"
VARIABLE = "MAC_INTEL_RUNNER"
LABELS = '["self-hosted","macOS","X64","mac-intel"]'
RUNNER = "mac-intel"
WORKFLOW = "macos.yml"
MAX_WAITING = 2
STUCK_MINUTES = 10


def decide(status, waiting):
    """Pure: name our runner while it is online or busy and at most MAX_WAITING jobs wait for it."""
    return status in ("online", "busy") and waiting <= MAX_WAITING


def stuck(runs_with_jobs, now, status):
    """Pure: runs to start again: their Intel job has waited for our absent runner longer than STUCK_MINUTES,
    and they were not started again yet. runs_with_jobs: (run, [jobs]) of the queued runs of the workflow."""
    if status in ("online", "busy"):
        return []
    found = []
    for run, jobs in runs_with_jobs:
        for job in jobs:
            waited = minutes(now, job["created_at"])
            if (job["status"] == "queued" and "self-hosted" in job["labels"]
                    and waited > STUCK_MINUTES and run["run_attempt"] == 1):
                found.append(run["id"])
                break
    return found


def minutes(now, timestamp):
    return (now - datetime.fromisoformat(timestamp.replace("Z", "+00:00"))).total_seconds() / 60


def api(path):
    return json.loads(subprocess.run(["gh", "api", path], capture_output=True, text=True, timeout=60, check=True).stdout)


def waiting_runs(now):
    """The queued runs of the Mac checks with their jobs; nothing older than two hours is looked at."""
    runs = api(f"repos/{REPOSITORY}/actions/workflows/{WORKFLOW}/runs?status=queued&per_page=50")["workflow_runs"]
    return [(run, api(f"repos/{REPOSITORY}/actions/runs/{run['id']}/jobs?per_page=50")["jobs"])
            for run in runs if minutes(now, run["created_at"]) < 120]


def main():
    now = datetime.now(timezone.utc)
    status = next((runner["status"] for runner in api(f"repos/{REPOSITORY}/actions/runners")["runners"]
                   if runner["name"] == RUNNER), None)
    runs = waiting_runs(now)
    waiting = sum(job["status"] == "queued" and "self-hosted" in job["labels"] for _, jobs in runs for job in jobs)
    named = any(variable["name"] == VARIABLE for variable in api(f"repos/{REPOSITORY}/actions/variables")["variables"])
    print(f"runner {status or 'absent'}, waiting {waiting}, variable {'set' if named else 'absent'}")
    if decide(status, waiting) and not named:
        subprocess.run(["gh", "variable", "set", VARIABLE, "--repo", REPOSITORY, "--body", LABELS], check=True, timeout=60)
        print("variable set: the Intel jobs go to the Mac")
    if not decide(status, waiting) and named:
        subprocess.run(["gh", "variable", "delete", VARIABLE, "--repo", REPOSITORY], check=True, timeout=60)
        print("variable deleted: the Intel jobs go to GitHub")
    for run_id in stuck(runs, now, status):
        subprocess.run(["gh", "run", "cancel", str(run_id), "--repo", REPOSITORY], check=False, timeout=60)
        # GitHub ends a cancelled run within seconds; its own API refuses to start a run again before that.
        for _ in range(10):
            time.sleep(3)
            if api(f"repos/{REPOSITORY}/actions/runs/{run_id}")["status"] == "completed":
                break
        subprocess.run(["gh", "run", "rerun", str(run_id), "--repo", REPOSITORY], check=True, timeout=60)
        print(f"run {run_id} cancelled and started again on GitHub's machines")


if __name__ == "__main__":
    main()
