#!/usr/bin/env python3
"""Which slow test jobs a push to main can leave out: those that passed on exactly these files in a PR of ours.

A PR is tested as GitHub's merge of it with main. If main has not moved, the landed commit has the same tree, so
the same tests would only repeat. A lane that passed keeps an artifact `tested-<lane>-<tree>`; this prints
`<lane>=true` for every lane whose artifact is there. Anything unclear prints false: then the tests simply run.
"""
import json
import subprocess
import sys

LANES = ("core", "native", "browser")


def passed(artifacts, name) -> bool:
    """Pure: a mark counts only from a run of this repository itself, for a fork could name its files at will."""
    return any(a.get("name") == name and not a.get("expired")
               and (run := a.get("workflow_run") or {}).get("repository_id") is not None
               and run.get("head_repository_id") == run["repository_id"] for a in artifacts)


def lines(tree, artifacts_of) -> list:
    """Pure over the reader: one output line per lane."""
    return [f"{lane}={'true' if passed(artifacts_of(f'tested-{lane}-{tree}'), f'tested-{lane}-{tree}') else 'false'}"
            for lane in LANES]


def read(repo, name) -> list:
    done = subprocess.run(["gh", "api", f"repos/{repo}/actions/artifacts?name={name}&per_page=100"],
                          capture_output=True, text=True, timeout=60)
    try:
        return json.loads(done.stdout)["artifacts"] if done.returncode == 0 else []
    except (ValueError, KeyError):
        return []


if __name__ == "__main__":
    print("\n".join(lines(sys.argv[2], lambda name: read(sys.argv[1], name))))
