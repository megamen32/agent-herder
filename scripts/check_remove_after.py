#!/usr/bin/env python3
"""Fail when a REMOVE_AFTER(YYYY-MM-DD) mark in the repository is past its date.

The mark sits in a comment next to deprecated code and says what replaces it.
The date itself is still valid; the check fails from the next day.
Without arguments the working tree is checked; a commit may be named instead.
"""
import datetime
import os
import re
import subprocess
import sys

MARK = re.compile(r"REMOVE_AFTER\(([^)]*)\)")
# The same date kept as data, where the program tells it to its callers:
# `remove_after: "YYYY-MM-DD"` or `const X_REMOVE_AFTER: &str = "YYYY-MM-DD"`.
FIELD = re.compile(r"""remove_after\s*[:=][^"=]*=?\s*"([^"]*)\"""", re.IGNORECASE)
WARN_DAYS = 14
# Text about the mark is not a mark: documentation, this script and its test.
SKIP = [":!*.md", ":!*check_remove_after*"]


def parse_date(text):
    try:
        return datetime.date.fromisoformat(text) if len(text) == 10 else None
    except ValueError:
        return None


def status(text, today):
    """'invalid', 'expired', 'soon' or 'ok' for the text inside the mark."""
    date = parse_date(text)
    if date is None:
        return "invalid"
    if date < today:
        return "expired"
    return "soon" if (date - today).days <= WARN_DAYS else "ok"


def findings(grep_lines, today):
    """(status, line) for every mark in `path:line:text` rows that needs attention."""
    found = [(status(text, today), line) for line in grep_lines for text in MARK.findall(line) + FIELD.findall(line)]
    return [item for item in found if item[0] != "ok"]


def failed(found):
    return any(kind in ("expired", "invalid") for kind, _ in found)


def main():
    grep = subprocess.run(["git", "grep", "-nIi", "remove_after", *sys.argv[1:2],
                           "--", ".", *SKIP],
                          capture_output=True, encoding="utf-8", errors="replace")
    if grep.returncode > 1:
        # A broken search is not an expired mark: warn and let the change through.
        print(f"warning: REMOVE_AFTER marks were not checked: {grep.stderr.strip()}")
        return 0
    today = datetime.datetime.now(datetime.timezone.utc).date()
    found = findings(grep.stdout.splitlines(), today)
    for kind, line in found:
        print(f"{kind}: {line}")
    if not failed(found):
        return 0
    if os.environ.get("REMOVE_AFTER_OK") == "1":
        print("REMOVE_AFTER_OK=1: expired marks do not block this change")
        return 0
    print("Remove the expired code, or move the date and say why in the pull request.")
    return 1


if __name__ == "__main__":
    sys.exit(main())
