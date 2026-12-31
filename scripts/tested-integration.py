#!/usr/bin/env python3
"""A promotion reuses test results only for an identical tree and exact, green integration parent."""
import json
import os
import subprocess


def passed(parents, main_tree, integration_tree, run, repo):
    """Pure: copied artifacts, failed reruns and non-integration jobs cannot stand in for the proof."""
    return (len(parents) == 2 and main_tree == integration_tree and bool(main_tree)
            and run.get("head_sha") == parents[1]
            and run.get("head_branch") == "integration"
            and run.get("event") == "push"
            and run.get("status") == "completed" and run.get("conclusion") == "success"
            and (run.get("head_repository") or {}).get("full_name") == repo)


def read(*argv):
    return subprocess.check_output(argv, text=True, timeout=30).strip()


def proven(repo):
    parents = read("git", "show", "-s", "--format=%P", "HEAD").split()
    if len(parents) != 2:
        return False
    main_tree = read("git", "rev-parse", "HEAD^{tree}")
    integration_tree = read("git", "rev-parse", f"{parents[1]}^{{tree}}")
    if main_tree != integration_tree:
        return False
    url = (f"repos/{repo}/actions/workflows/fleet-session.yml/runs"
           f"?branch=integration&event=push&head_sha={parents[1]}&per_page=1")
    runs = json.loads(read("gh", "api", url)).get("workflow_runs", [])
    return passed(parents, main_tree, integration_tree, next(iter(runs), {}), repo)


if __name__ == "__main__":
    try:
        print(str(proven(os.environ["GITHUB_REPOSITORY"])).lower())
    except (OSError, ValueError, subprocess.SubprocessError):
        print("false")  # Have CI run the tests if its receipt cannot be read.
