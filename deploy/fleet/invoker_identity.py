"""Who started this rollout, and is another one running?

Pure functions build the identity (`chain_from`, `identity`) and judge a marker left by
another rollout (`holder_warning`); `begin` is the edge that reads /proc, writes the
sidecar `ci-receipts/<sha>.invoker.json` and the per-unit marker, and warns. The record
never keeps arguments or arbitrary environment (only an allowlist of session markers),
so no secret can land in it. Every failure only warns: attribution must never block a release.
"""

from __future__ import annotations

import json
import os
import sys
from collections.abc import Callable
from pathlib import Path

SESSION_ENV = ("CODEX_THREAD_ID", "CODEX_SESSION_ID", "HERDER_SESSION", "HERDER_SESSION_REF",
               "CLAUDE_CODE_SESSION_ID", "OPENCODE_SESSION_ID")
AGENTS = ("codex", "claude", "opencode", "zcode", "hermes", "qoder", "gemini", "sshd")


def chain_from(read_proc: Callable[[int], tuple | None], pid: int, depth: int = 12) -> list[dict]:
    """The parent chain from `pid` upward: pid, ppid, command name only (no arguments)."""
    chain: list[dict] = []
    seen: set[int] = set()
    while pid and pid not in seen and len(chain) < depth:
        row = read_proc(pid)
        if row is None:
            break
        ppid, comm, _args = row
        chain.append({"pid": pid, "ppid": ppid, "comm": comm})
        seen.add(pid)
        pid = ppid
    return chain


def identity(environ: dict, chain: list[dict], *, user: str, cwd: str) -> dict:
    session = {key: environ[key] for key in SESSION_ENV if environ.get(key)}
    ssh = (environ.get("SSH_CLIENT") or "").split(" ")[0] or None
    names = [c["comm"] for c in chain]
    agent = next((a for a in AGENTS if a != "sshd" and any(a in n for n in names)), "unknown")
    return {"agent": agent, "session": session, "ssh_client": ssh, "user": user, "cwd": cwd, "chain": chain}


def holder_warning(marker: dict | None, *, alive: bool, my_pid: int) -> str | None:
    """Pure: a loud line when a different, still running rollout left its marker."""
    if not marker or not alive or marker.get("pid") == my_pid:
        return None
    who = marker.get("invoker", {})
    session = ",".join(f"{k}={v}" for k, v in (who.get("session") or {}).items()) or "no session id"
    return (f"ANOTHER ROLLOUT IS RUNNING: pid {marker.get('pid')} sha {str(marker.get('sha'))[:8]} "
            f"started {marker.get('started')} by {who.get('agent', 'unknown')} ({session}) "
            f"user {who.get('user')} in {who.get('cwd')}")


def _read_proc(pid: int):
    try:
        stat = Path(f"/proc/{pid}/stat").read_text()
        comm = stat[stat.index("(") + 1:stat.rindex(")")]
        ppid = int(stat[stat.rindex(")") + 2:].split()[1])
        return ppid, comm, ""
    except (OSError, ValueError):
        return None


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
        return True
    except PermissionError:
        return True
    except OSError:
        return False


def _now() -> str:
    import time
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def begin(catalog: Path, args, *, state_dir: Path | None = None, environ: dict | None = None,
          pid: int | None = None, read_proc: Callable = _read_proc, alive: Callable = _alive,
          warn: Callable[[str], None] | None = None, user: str | None = None, cwd: str | None = None,
          now: Callable[[], str] = _now) -> Path:
    """Edge: record the invoker, warn about a foreign live rollout, leave a marker. Returns `catalog`."""
    warn = warn or (lambda text: print(text, file=sys.stderr))
    try:
        state_dir = state_dir or Path.home() / ".local/state/agent-herder"
        environ = os.environ if environ is None else environ
        pid = os.getpid() if pid is None else pid
        who = identity(environ, chain_from(read_proc, pid), user=user or os.environ.get("USER", "?"),
                       cwd=cwd or os.getcwd())
        marker_path = state_dir / f"rollout-active-{args.unit}.json"
        try:
            previous = json.loads(marker_path.read_text())
        except (OSError, ValueError):
            previous = None
        text = holder_warning(previous, alive=bool(previous) and alive(int(previous.get("pid", 0))), my_pid=pid)
        if text:
            warn(text)
        record = {"pid": pid, "sha": args.sha, "previous_sha": args.previous_sha, "started": now(), "invoker": who}
        marker_path.write_text(json.dumps(record, sort_keys=True))
        receipts = catalog / "ci-receipts"
        receipts.mkdir(exist_ok=True)
        sidecar = receipts / f"{args.sha}.invoker.json"
        try:
            history = json.loads(sidecar.read_text())
        except (OSError, ValueError):
            history = []
        sidecar.write_text(json.dumps(history + [record], indent=2, sort_keys=True) + "\n")
    except (OSError, ValueError, AttributeError) as error:
        warn(f"invoker identity not recorded: {type(error).__name__}: {error}")
    return catalog
