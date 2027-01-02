#!/usr/bin/env python3
"""Keep the existing release version check until the CI marks release gate replaces it."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess

from release_channel import parse_version

def version_key(text):
    return (int(text),) if re.fullmatch(r"[0-9]+", text) else parse_version(text)


def path_findings(entries, existing, current):
    due = []
    for item in entries:
        old, replacement, removal = (item[key] for key in ("old", "replacement", "remove_in"))
        deadline = version_key(removal)
        if deadline is None or (current and len(deadline) != len(current)):
            raise ValueError(f"{old}: invalid removal version {removal!r}")
        if old in existing and current and current >= deadline:
            due.append(f"{old} is still present at removal version {removal}; use {replacement}")
    return due


def git(*args):
    return subprocess.check_output(["git", *args], text=True, errors="replace")


def current_version(explicit):
    if explicit:
        return version_key(explicit)
    if Path("VERSION").is_file():
        return version_key(Path("VERSION").read_text().strip())
    return max(filter(None, map(parse_version, git("tag", "--list", "v*").splitlines())), default=None)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", default="docs/replaced-code.json")
    parser.add_argument("--version")
    parser.add_argument("--expiry-only", action="store_true", required=True)
    args = parser.parse_args()
    entries = json.loads(Path(args.manifest).read_text())["paths"]
    version = current_version(args.version)
    if args.version and version is None:
        parser.error(f"invalid version: {args.version!r}")

    existing = {item["old"] for item in entries if os.path.lexists(item["old"])}
    due = path_findings(entries, existing, version)
    for problem in due:
        print(problem)
    counts = f"blocked_paths=0 emergency_paths=0 disabled_settings=0 overdue_paths={len(due)}"
    print(counts)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a") as out:
            print(f"Replaced code: {counts}", file=out)
    return int(bool(due))


if __name__ == "__main__":
    raise SystemExit(main())
