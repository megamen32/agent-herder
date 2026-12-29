#!/usr/bin/env python3
"""Codex hook: refuse a prompt in a project that must not use this account.

Codex is signed in to the GPT account `maha`. The owner (2026-12-29) wants some
projects to run on `pro100` only, and that account lives in OpenCodex, which
OpenCode uses. The list is in `projects.json` next to this file.

`blocked` decides, `main` does the I/O. In doubt the prompt passes.
"""
import json
import subprocess
import sys
from pathlib import Path


def repo_name(url):
    """The last part of a git remote, without `.git`, in lower case."""
    name = url.strip().rstrip("/").replace(":", "/").rsplit("/", 1)[-1]
    return name.removesuffix(".git").lower()


def inside(path, folder):
    return path == folder or path.startswith(folder.rstrip("/") + "/")


def blocked(rules, cwd, remote):
    """The label of the forbidden project this folder belongs to, or None."""
    repo = repo_name(remote)
    for label, rule in rules["projects"].items():
        repos = [name.lower() for name in rule.get("repos", [])]
        if (repo and repo in repos) or any(inside(cwd, f) for f in rule.get("folders", [])):
            return label
    return None


def refusal(label):
    return (
        f"Проект «{label}» работает только с аккаунтом pro100, а Codex вошёл в маху. "
        "Запустите эту задачу в OpenCode: там модели GPT идут через pro100. "
        "(Codex is signed in to maha, this project may use pro100 only: run it in OpenCode, "
        "model opencodex/gpt-6.3-astra.)"
    )


def remote_of(cwd):
    result = subprocess.run(
        ["git", "-C", cwd, "remote", "get-url", "origin"],
        capture_output=True, text=True, timeout=3, check=False,
    )
    return result.stdout if result.returncode == 0 else ""


def main():
    try:
        rules = json.loads(Path(__file__).with_name("projects.json").read_text())
        cwd = str(Path(json.load(sys.stdin)["cwd"]).resolve())
        label = blocked(rules, cwd, remote_of(cwd))
    except Exception as error:  # noqa: BLE001  fail open: a broken guard must not stop Codex
        print(f"account guard skipped: {error}", file=sys.stderr)
        return 0
    if label:
        print(json.dumps({"decision": "block", "reason": refusal(label)}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
