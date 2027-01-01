#!/usr/bin/env python3
"""Runs before the first step of every job on our Mac (ACTIONS_RUNNER_HOOK_JOB_STARTED).

The repository is public and a fork may name our runner in its own workflow file. The hook is set in the
runner's environment, not in that file, so it ends such a job before any step of it has run.
"""
import json
import os
import sys

REPOSITORY = "megamen32/agent-herder"
# What macos.yml is started by; pull_request_target, workflow_run and the rest never get this machine.
EVENTS = ("push", "pull_request", "schedule", "workflow_dispatch")


def allowed(event_name, repository, payload):
    """Pure: may this job run here? Only our own repository, and a pull request only from its own branch."""
    head = ((payload.get("pull_request") or {}).get("head") or {}).get("repo") or {}
    return (repository == REPOSITORY and event_name in EVENTS
            and (event_name != "pull_request" or head.get("full_name") == REPOSITORY))


def main(env=os.environ):
    try:
        with open(env.get("GITHUB_EVENT_PATH", "/nonexistent"), encoding="utf-8") as file:
            payload = json.load(file)
    except (OSError, ValueError):
        payload = {}
    if allowed(env.get("GITHUB_EVENT_NAME", ""), env.get("GITHUB_REPOSITORY", ""), payload):
        return 0
    print(f"This Mac runs jobs of {REPOSITORY} from its own branches only.", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
