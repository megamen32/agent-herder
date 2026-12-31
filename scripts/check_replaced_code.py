#!/usr/bin/env python3
"""Block edits that add code to paths being replaced."""
from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import subprocess
from pathlib import Path


FALSE = re.compile(r"\b(?:false|off|disabled)\b", re.IGNORECASE)


def _date(value: str) -> dt.date | None:
    try:
        return dt.date.fromisoformat(value)
    except (TypeError, ValueError):
        return None


def findings(manifest: dict, added_lines: list[str], path: str, today: dt.date) -> list[str]:
    result = []
    for item in manifest.get("paths", []):
        if item.get("old") != path:
            continue
        replacement = item.get("replacement", "the replacement")
        for line in added_lines:
            if line.startswith("+") and not line.startswith("+++"):
                result.append(f"added code in {path}; use {replacement}")
                break
    for item in manifest.get("disabled_features", []):
        setting = item.get("setting", "")
        if setting and any(setting in line and FALSE.search(line) for line in added_lines if line.startswith("+")):
            result.append(f"{setting} is added disabled; use {item.get('replacement', 'the replacement')}")
    return result


def expired_paths(manifest: dict, existing_paths: list[str], today: dt.date) -> list[str]:
    result = []
    for item in manifest.get("paths", []):
        date = _date(item.get("remove_after"))
        old = item.get("old", "")
        if date and date < today and old in existing_paths:
            result.append(f"{old} remains after {date.isoformat()}; use {item.get('replacement', 'the replacement')}")
    return result


def _diff(base: str | None) -> list[tuple[str, list[str]]]:
    args = ["git", "diff", "--no-ext-diff", "--unified=0"]
    if base:
        args.append(base)
    args.extend(["--", "."])
    completed = subprocess.run(args, check=True, capture_output=True, text=True)
    path, lines, rows = None, [], []
    result = []
    for raw in completed.stdout.splitlines():
        if raw.startswith("+++ b/"):
            if path is not None:
                result.append((path, rows))
            path, rows = raw[6:], []
        elif raw.startswith("+") or raw.startswith("-"):
            rows.append(raw)
    if path is not None:
        result.append((path, rows))
    return result


def _existing(manifest: dict) -> list[str]:
    return [item["old"] for item in manifest.get("paths", []) if Path(item.get("old", "")).exists()]


def _emergency_reason() -> str | None:
    body_path = os.environ.get("REPLACED_CODE_PR_BODY")
    if body_path and Path(body_path).exists():
        body = Path(body_path).read_text(encoding="utf-8", errors="replace")
        match = re.search(r"Replaced-code emergency:\s*(.+)", body, re.IGNORECASE)
        return match.group(1).strip() if match else None
    return None


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest", default="docs/replaced-code.json")
    parser.add_argument("--base", default=os.environ.get("GITHUB_BASE_SHA"))
    parser.add_argument("--today", default=None)
    args = parser.parse_args(argv)
    manifest = json.loads(Path(args.manifest).read_text(encoding="utf-8"))
    today = _date(args.today) if args.today else dt.datetime.now(dt.timezone.utc).date()
    if today is None:
        raise SystemExit("--today must be YYYY-MM-DD")
    problems = []
    for path, rows in _diff(args.base):
        problems.extend(findings(manifest, rows, path, today))
    problems.extend(expired_paths(manifest, _existing(manifest), today))
    reason = _emergency_reason()
    if reason:
        problems = [item for item in problems if not item.startswith("added code in ")]
        print(f"Replaced-code emergency exception: {reason}")
    for problem in problems:
        print(problem)
    if problems:
        print("Remove the old edit, use its replacement, or add a reasoned emergency exception.")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
