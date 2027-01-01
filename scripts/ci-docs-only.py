#!/usr/bin/env python3
"""Classify a Git NUL-delimited path list for the fast PR lane."""
import sys

ROOT_DOCS = {b"AGENTS.md", b"README.md", b"CHANGELOG.md", b"CONTRIBUTING.md", b"ROADMAP.md"}


def docs_only(diff: bytes) -> bool:
    if not diff.endswith(b"\0"):
        return False
    return all(path in ROOT_DOCS or (path.startswith(b"docs/") and path.endswith(b".md"))
               for path in diff[:-1].split(b"\0"))


if __name__ == "__main__":
    print(f"docs-only={str(docs_only(sys.stdin.buffer.read())).lower()}")
