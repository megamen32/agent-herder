#!/usr/bin/env python3
"""Worker command: check a clean pinned commit, push it normally, publish its own receipt."""
import argparse
import fnmatch
import json
import os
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
    commands = [default] if default and not paths else []
    for path in paths:
        matched = [rule["argv"] for rule in rules
                   if any(fnmatch.fnmatchcase(path, pattern) for pattern in rule["paths"])]
        for argv in matched or ([default] if default else []):
            if argv not in commands:
                commands.append(argv)
    if any(not isinstance(argv, list) or not argv or
           not all(isinstance(arg, str) and arg for arg in argv) for argv in commands):
        raise ValueError("invalid configured argv")
    return commands


def check_outcome(code):
    if code in (None, 75, 125):
        return "NOT_CHECKED"
    return "PASSED" if code == 0 else "FAILED"


def run_check(argv):
    if shutil.which(argv[0]) is None:
        return None
    if argv[0] == "cargo":
        # A cargo shim can be present without the repository's Rust toolchain.
        try:
            if subprocess.run(["cargo", "--version"], timeout=45).returncode:
                return None
        except subprocess.TimeoutExpired:
            return None
    return subprocess.run(argv).returncode


def check(commands, min_free_bytes):
    if commands and shutil.disk_usage(Path.cwd()).free < min_free_bytes:
        print("local check deferred: not enough disk space", file=sys.stderr)
        return "NOT_CHECKED"
    outcome = "PASSED"
    for argv in commands:
        result = check_outcome(run_check(argv))
        if result == "FAILED":
            print(f"local check failed: {argv!r}", file=sys.stderr)
            return result
        if result == "NOT_CHECKED":
            print(f"local check deferred: toolchain or build resources unavailable for {argv!r}",
                  file=sys.stderr)
            outcome = result
    return outcome


def remote_head(ref):
    rows = git("ls-remote", "--refs", "origin", ref).splitlines()
    return rows[0].split("\t")[0] if rows else None


def latest_receipt(repo, sha):
    # The combined response lists only the latest status of each context.
    page = 1
    while True:
        response = json.loads(subprocess.check_output(
            ["gh", "api", f"repos/{repo}/commits/{sha}/status?per_page=100&page={page}"], text=True))
        if response["sha"] != sha:
            raise ValueError("status API did not return the requested SHA")
        statuses = response["statuses"]
        for status in statuses:
            if status["context"] == CONTEXT:
                return status["state"], status["description"]
        if len(statuses) < 100:
            return None
        page += 1


def write_receipt(repo, sha, outcome, blob):
    state = {"PASSED": "success", "NOT_CHECKED": "error", "FAILED": "failure"}[outcome]
    expected = state, f"{outcome} {blob}"
    previous = latest_receipt(repo, sha)
    if previous == expected or (outcome == "NOT_CHECKED" and previous in
                                (("success", f"PASSED {blob}"), ("failure", f"FAILED {blob}"))):
        return
    try:
        subprocess.run(["gh", "api", f"repos/{repo}/statuses/{sha}", "--silent",
                        "-f", f"state={state}", "-f", f"context={CONTEXT}",
                        "-f", f"description={expected[1]}"], check=True)
    except subprocess.CalledProcessError:
        if latest_receipt(repo, sha) != expected:
            raise


def publish(repo, branch):
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo):
        raise ValueError("invalid repository")
    if branch in ("main", "master", "integration"):
        raise ValueError("ref reserved")
    git("check-ref-format", "refs/heads/" + branch)
    remotes = (f"https://github.com/{repo}.git", f"https://github.com/{repo}",
               f"git@github.com:{repo}.git", f"git@github.com:{repo}")
    push_urls = git("remote", "get-url", "--push", "--all", "origin").splitlines()
    if (git("remote", "get-url", "origin").strip() not in remotes or
            len(push_urls) != 1 or push_urls[0] not in remotes):
        raise ValueError("origin does not match the repository")
    if shutil.which("gh") is None:
        raise ValueError("gh is required to publish the commit status")
    sha = clean_head()
    git("fetch", "--no-tags", "origin", f"+refs/heads/main:{BASE}")
    # Read configuration only from the fetched default-branch commit, not the PR tree.
    base = git("rev-parse", BASE).strip()
    blob = git("rev-parse", f"{base}:{CONFIG}").strip()
    if not SHA.fullmatch(blob):
        raise ValueError("invalid configuration blob")
    config = json.loads(git("show", f"{base}:{CONFIG}"))
    minimum = config.get("min_free_bytes", 0)
    if type(minimum) is not int or minimum < 0:
        raise ValueError("invalid free-space threshold")
    changed = subprocess.check_output(
        ["git", "diff", "--no-renames", "--name-only", "-z", f"{base}...{sha}"])
    paths = os.fsdecode(changed).split("\0")
    outcome = check(select(config, [p for p in paths if p]), minimum)
    if clean_head() != sha:
        raise ValueError("HEAD changed during local check")
    ref = f"refs/heads/{branch}"
    current = remote_head(ref)
    if outcome == "FAILED":
        # Rechecking an already pushed SHA must revoke its deferred receipt.
        if current == sha:
            write_receipt(repo, sha, outcome, blob)
        raise ValueError("local check failed; no push")
    if current != sha:
        try:
            subprocess.run(["git", "push", "origin", f"{sha}:{ref}"], check=True)
        except subprocess.CalledProcessError:
            if remote_head(ref) != sha:
                raise
    write_receipt(repo, sha, outcome, blob)
    print(f"{sha} {outcome}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--branch", required=True)
    args = parser.parse_args()
    try:
        # Use the repository root, even if a worker ran the command from a subdirectory.
        os.chdir(git("rev-parse", "--show-toplevel").strip())
        publish(args.repo, args.branch)
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        print(f"local pre-push stopped: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

