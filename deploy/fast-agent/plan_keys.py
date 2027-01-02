#!/usr/bin/env python3
"""Puts a coding plan's key, from where OpenCode keeps it, into one FastAgent run.

    plan_keys.py /path/to/fast-agent go --model <model> ...

Only the run that asks for a plan's model gets that plan's key. A model overlay names
the variable (`api_key_env`). Nothing is printed or copied to another file.
"""
import json
import os
import re
import sqlite3
import sys
from pathlib import Path


def source(argv):
    """(variable, where, name) for the asked model, or None."""
    model = next((value for flag, value in zip(argv, argv[1:]) if flag == "--model"), "")
    account = re.fullmatch(r"zai-coding-plan-herder-([a-z0-9-]+)/\1/[^/]+", model)
    if account:
        return (f"HERDER_{account[1].upper().replace('-', '_')}_API_KEY", "file", f"{account[1]}.key")
    if model.startswith("minimax-coding-plan/"):
        return ("HERDER_MINIMAX_API_KEY", "database", "minimax-coding-plan")
    return None


def read(wanted, config, data):
    """Effect at the edge: the key, or an exit that names what is missing."""
    _, where, name = wanted
    try:
        if where == "file":
            key = (config / name).read_text().strip()
        else:
            db = sqlite3.connect(f"file:{data / 'opencode.db'}?mode=ro", uri=True)
            try:
                row = db.execute("select value from credential where integration_id=? and active=1", (name,)).fetchone()
            finally:
                db.close()
            key = json.loads(row[0])["key"].strip() if row else ""
    except (OSError, sqlite3.Error, ValueError, KeyError):
        key = ""
    if not key:
        sys.exit(f"plan_keys: no usable key for {name}")
    return key


if __name__ == "__main__":
    program = sys.argv[1]
    wanted = source(sys.argv[2:])
    if wanted:
        home = Path.home()
        os.environ[wanted[0]] = read(wanted, home / ".config/opencode", home / ".local/share/opencode")
    os.execv(program, sys.argv[1:])
