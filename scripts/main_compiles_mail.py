#!/usr/bin/env python3
"""Writes to the agents mail when main stops compiling, and wakes the author of the merge that broke it.

Reads the runs of .github/workflows/main-compiles.yml. Pure rules (broken, author, lines) and a thin edge.
The topic file is the only memory: a commit already named there is not reported again.
"""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import subprocess
import sys

ME = "main-compiles"
SESSION = re.compile(r"^Claude-Session: https://claude\.ai/code/(session_\w+)\s*$", re.M)


def broken(runs):
    """The newest finished run when it failed. Cancelled runs say nothing: a newer merge replaced them."""
    said = [run for run in runs if run["conclusion"] in ("success", "failure", "timed_out")]
    newest = max(said, key=lambda run: run["run_number"], default=None)
    return newest if newest and newest["conclusion"] != "success" else None


def author(message):
    """The session that wrote the last commit of a squashed merge, when the message names one."""
    return (SESSION.findall(message) or [None])[-1]


def lines(run, message, now):
    """What to append to the topic: the author as a member with a session, so the letter wakes it, and the letter."""
    session, title = author(message), message.split("\n", 1)[0]
    letter = {"from": ME, "tag": "important", "at": now, "text":
              f"main не собирается после {run['head_sha']} ({title}). {run['html_url']} "
              "Автор последнего мержа, почините отдельным маленьким PR; причиной может быть и мерж перед ним."}
    if not session:
        return [letter]
    join = {"type": "join", "from": session, "session": f"claude-web:{session}", "at": now}
    return [join, {**letter, "to": [session]}]


def gh(path):
    return json.loads(subprocess.run(["gh", "api", path], capture_output=True, text=True, timeout=60, check=True).stdout)


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--repo", default="megamen32/agent-herder")
    parser.add_argument("--topic", type=Path,
                        default=Path.home() / ".local/state/agent-herder/channels/topics/agents.jsonl")
    args = parser.parse_args(argv)
    run = broken(gh(f"repos/{args.repo}/actions/workflows/main-compiles.yml/runs?branch=main&per_page=20")["workflow_runs"])
    if not run or f"после {run['head_sha']} (" in args.topic.read_text(encoding="utf-8"):
        return
    message = gh(f"repos/{args.repo}/commits/{run['head_sha']}")["commit"]["message"]
    now = datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")
    text = "".join(json.dumps(line, ensure_ascii=False) + "\n" for line in lines(run, message, now))
    with args.topic.open("ab", buffering=0) as topic:
        topic.write(text.encode())


if __name__ == "__main__":
    main(sys.argv[1:])
