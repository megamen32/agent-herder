#!/usr/bin/env python3
"""Worker command: check a clean pinned commit, push it normally, publish its own receipt."""
import argparse
import fnmatch
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

CONFIG = ".herder-prepush.json"
BASE = "refs/remotes/origin/main"
CONTEXT = "herder / local prepush"
SHA = re.compile(r"[0-9a-f]{40}")


def git(*args):
    return subprocess.check_output(["git", *args], text=True)


def clean_head():
    if git("status", "--porcelain", "--untracked-files=all"):
        raise ValueError("working tree is not clean")
    sha = git("rev-parse", "HEAD").strip()
    if not SHA.fullmatch(sha):
        raise ValueError("invalid HEAD")
    return sha


def select(config, paths):
    """Select each named argv at most once; unmatched paths use the fallback."""
    default = config["default"]
    rules = config.get("rules", [])
    commands = [default] if not paths else []
    for path in paths:
        matched = [rule["argv"] for rule in rules
                   if any(fnmatch.fnmatchcase(path, pattern) for pattern in rule["paths"])]
        for argv in matched or [default]:
            if argv not in commands:
                commands.append(argv)
    if any(not isinstance(argv, list) or not argv or
           not all(isinstance(arg, str) and arg for arg in argv) for argv in commands):
        raise ValueError("invalid configured argv")
    return commands


def check(commands, min_free_bytes):
    unavailable = False
    if shutil.disk_usage(Path.cwd()).free < min_free_bytes:
        return "error", "NOT_CHECKED"
    for argv in commands:
        if shutil.which(argv[0]) is None:
            unavailable = True
            continue
        result = subprocess.run(argv, timeout=300)
        if result.returncode == 125:  # Repository's explicit infrastructure-unavailable contract.
            unavailable = True
        elif result.returncode != 0:
            raise ValueError("local check failed")
    return ("error", "NOT_CHECKED") if unavailable else ("success", "PASSED")


def publish(repo, branch):
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo):
        raise ValueError("invalid repository")
    if branch in ("main", "master", "integration"):
        raise ValueError("ref reserved")
    git("check-ref-format", "refs/heads/" + branch)
    remote = git("remote", "get-url", "origin").strip()
    if remote not in (f"https://github.com/{repo}.git", f"https://github.com/{repo}",
                      f"git@github.com:{repo}.git", f"git@github.com:{repo}"):
        raise ValueError("origin does not match the repository")
    sha = clean_head()
    # Read configuration only from the locally fetched default-branch commit, not the PR tree.
    base = git("rev-parse", BASE).strip()
    blob = git("rev-parse", f"{base}:{CONFIG}").strip()
    if not SHA.fullmatch(blob):
        raise ValueError("invalid configuration blob")
    config = json.loads(git("show", f"{base}:{CONFIG}"))
    minimum = config.get("min_free_bytes", 0)
    if type(minimum) is not int or minimum < 0:
        raise ValueError("invalid free-space threshold")
    paths = git("diff", "--no-renames", "--name-only", "-z", f"{base}...{sha}").split("\0")
    state, description = check(select(config, [p for p in paths if p]), minimum)
    if clean_head() != sha:
        raise ValueError("HEAD changed during local check")
    # Push the tested object, never whatever happens to be HEAD afterwards. No force.
    subprocess.run(["git", "push", "origin", f"{sha}:refs/heads/{branch}"], check=True)
    subprocess.run(["gh", "api", f"repos/{repo}/statuses/{sha}", "-f", f"state={state}",
                    "-f", f"context={CONTEXT}", "-f", f"description={description} {blob}"], check=True)
    print(f"{sha} {description}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--branch", required=True)
    args = parser.parse_args()
    try:
        # Use the repository root, even if a worker ran the command from a subdirectory.
        import os
        os.chdir(git("rev-parse", "--show-toplevel").strip())
        publish(args.repo, args.branch)
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        print(f"local pre-push stopped: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

