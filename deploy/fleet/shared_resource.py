"""Tell other agents that this rollout restarts a service. Advisory only.

The pure functions build the request (`request`) and read the answer (`warning`);
`ask` is the edge that runs the release's own `herder-http --named-lease`, which works on
files and needs no running herder. Whatever goes wrong here (somebody holds the resource,
the binary is old or missing, a file is broken, no answer in time) is printed and the
rollout goes on: occupancy must never block a release.
"""

from __future__ import annotations

from contextlib import contextmanager
import json
import os
from pathlib import Path
import subprocess
import sys
import time

TIMEOUT_S = 3.0  # herder may be down or starting right now
TTL_S = 900      # an interrupted script frees the resource by itself
RESOURCES = {"agent-herder.service": "herder-restart"}


def resource_for(unit: str) -> str:
    return RESOURCES.get(unit, unit.removesuffix(".service") + "-restart")


def request(action: str, unit: str, *, pid: int, host: str, now: int, purpose: str = "") -> dict:
    return {"resource": resource_for(unit), "action": action, "session": f"rollout-{unit}-{pid}",
            "ttl": TTL_S, "now": now, "id": f"rollout-{pid}", "announce": action == "acquire",
            "info": {"purpose": purpose, "host": host, "pid": pid}}


def undo(unit: str, rollback: bool) -> str:
    """Pure: the line that the rollout leaves in the mail names the way back, so nobody writes it by hand."""
    return "; undo: herder-rollout back" if resource_for(unit) == "herder-restart" and not rollback else ""


def warning(unit: str, answer: object) -> str | None:
    """Pure: herder-http words the advice; here only "taken", "unknown" or silence. Accepts any JSON."""
    name = resource_for(unit)
    if not isinstance(answer, dict) or answer.get("error") or answer.get("lease"):
        return f"{name}: occupancy unknown, going on without it"
    if isinstance(answer.get("advice"), str):
        return answer["advice"]
    if answer.get("held_by") or answer.get("holder"):
        return f"{name} is taken; this does not stop the rollout"
    return None


def ask(binary: Path, body: dict) -> object:
    try:
        done = subprocess.run([str(binary), "--named-lease"], input=json.dumps(body), text=True,
                              capture_output=True, timeout=TIMEOUT_S)
        return json.loads(done.stdout) if done.returncode == 0 else None
    except Exception:  # advisory: no failure here may reach the rollout
        return None


def _body(action: str, unit: str, purpose: str = "") -> dict:
    return request(action, unit, pid=os.getpid(), host=os.uname().nodename, now=int(time.time()), purpose=purpose)


def _binary(catalog: Path, sha: str) -> Path:
    return catalog / "releases" / sha / "herder-http"


def _say(line: str | None) -> None:
    if line:
        try:
            print("WARNING: " + line, file=sys.stderr, flush=True)
        except (OSError, ValueError):
            pass


def planned(args) -> dict:
    """What a plan without --apply adds: who holds the resource now, if anybody."""
    answer = ask(_binary(args.fleet_dir.expanduser(), args.sha), _body("status", args.unit))
    line = warning(args.unit, answer) if answer else None
    return {"occupied": line} if line else {}


@contextmanager
def occupied(catalog: Path, args):
    """Hold the resource for the rollout, its checks and an automatic rollback."""
    binary = _binary(catalog, args.sha)
    kind = "rollback" if args.rollback else "rollout"
    purpose = f"{kind} {args.unit} {args.previous_sha[:8]} → {args.sha[:8]}{undo(args.unit, args.rollback)}"
    _say(warning(args.unit, ask(binary, _body("acquire", args.unit, purpose))))
    try:
        yield
    finally:
        # Also after an unknown answer: the acquire may have been recorded.
        ask(binary, _body("release", args.unit))
        ask(binary, _body("cancel", args.unit))
