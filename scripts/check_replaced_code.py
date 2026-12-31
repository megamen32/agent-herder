#!/usr/bin/env python3
"""Check replacement manifests and new default-off switches at the PR boundary."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess

from release_channel import parse_version

SETTING = re.compile(
    r"""^\s*(?:(?:pub\s+)?(?:const|let|export const)\s+)?["']?([\w-]+)["']?"""
    r"""(?:\s*:\s*(?:bool|boolean)\b)?\s*[:=]\s*(["']?[\w-]+["']?)(?=\s|[,;}]|$)"""
)
GO_FLAG = re.compile(r'''\bflag\.Bool(?:Var)?\(\s*(?:&\w+,\s*)?"([\w-]+)"\s*,\s*(true|false)\b''')
FALSE = {"false", "off", "disabled", "0", "no"}


def version_key(text):
    return (int(text),) if re.fullmatch(r"[0-9]+", text) else parse_version(text)


def emergency_reason(event):
    pr = event.get("pull_request") or {}
    for line in (pr.get("body") or "").splitlines():
        match = re.fullmatch(r"Replaced-code emergency:[ \t]*(\S.*)", line, re.IGNORECASE)
        if match:
            return match[1].strip()
    return None


def added_paths(numstat):
    return {path for record in numstat.split("\0") if record
            for added, _, path in [record.split("\t", 2)]
            if added.isdecimal() and int(added) > 0}


def switch(line):
    match = SETTING.match(line) or GO_FLAG.search(line)
    if not match:
        return None
    key, value = match.groups()
    normalized = key.lower().replace("-", "_")
    if not (normalized.startswith(("enable_", "feature_")) or
            normalized.endswith(("_enabled", "_feature")) or "_enable_" in normalized):
        return None
    return key, value.strip("\\\"'").lower() in FALSE


def disabled_switches(patch):
    """Recognize newly introduced switches, not edits to an existing setting."""
    findings = set()
    for chunk in patch.split("\ndiff --git "):
        header, _, hunks = chunk.partition("\n@@ ")
        path = next((line[6:] for line in header.splitlines() if line.startswith("+++ b/")), "")
        p = Path(path)
        if (p.suffix not in {".rs", ".go", ".toml", ".json", ".yaml", ".yml", ".env",
                             ".sh", ".ts", ".tsx", ".py", ".service"} or
                "tests" in p.parts or "testdata" in p.parts or
                re.search(r"(?:[_.-]tests?|[_.-]spec)\.", p.name)):
            continue
        removed, added = set(), set()
        for line in hunks.splitlines():
            if line.startswith(("+", "-")) and (setting := switch(line[1:])):
                key, off = setting
                if line[0] == "-":
                    removed.add(key)
                elif off:
                    added.add(key)
        findings.update(f"{path}: new setting {key} defaults off; ship it on or remove it"
                        for key in added - removed)
    return sorted(findings)


def path_findings(entries, additions, existing, current):
    edits, due = [], []
    for item in entries:
        old, replacement, removal = (item[key] for key in ("old", "replacement", "remove_in"))
        deadline = version_key(removal)
        if deadline is None or (current and len(deadline) != len(current)):
            raise ValueError(f"{old}: invalid removal version {removal!r}")
        if old in additions:
            edits.append(f"added code in {old}; use {replacement}")
        if old in existing and current and current >= deadline:
            due.append(f"{old} is still present at removal version {removal}; use {replacement}")
    return edits, due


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
    parser.add_argument("--base", default="HEAD")
    parser.add_argument("--version")
    parser.add_argument("--expiry-only", action="store_true")
    args = parser.parse_args()
    entries = json.loads(Path(args.manifest).read_text())["paths"]
    event_path = os.environ.get("GITHUB_EVENT_PATH")
    event = json.loads(Path(event_path).read_text()) if event_path else {}
    reason = emergency_reason(event)
    version = current_version(args.version)
    if args.version and version is None:
        parser.error(f"invalid version: {args.version!r}")

    additions, disabled = set(), []
    if not args.expiry_only:
        base = "origin/main" if args.base == "0" * 40 else args.base
        if event.get("pull_request"):
            base = git("merge-base", base, "HEAD").strip()
        diff = ("--no-ext-diff", "--no-textconv", "--no-renames", base, "--")
        additions = added_paths(git("diff", "--numstat", "-z", *diff))
        disabled = disabled_switches(git("diff", "--unified=0", *diff))
    existing = {item["old"] for item in entries if os.path.lexists(item["old"])}
    edits, due = path_findings(entries, additions, existing, version)
    for problem in edits + disabled + due:
        print(("emergency exception: " if reason and problem in edits else "") + problem)
    counts = (f"blocked_paths={0 if reason else len(edits)} emergency_paths={len(edits) if reason else 0} "
              f"disabled_settings={len(disabled)} overdue_paths={len(due)}")
    print(counts)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a") as out:
            print(f"Replaced code: {counts}", file=out)
    return int(bool((edits and not reason) or disabled or due))


if __name__ == "__main__":
    raise SystemExit(main())
