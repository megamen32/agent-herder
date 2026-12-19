"""Post-restart verification of a rollout, with automatic rollback.

`evaluate` is the pure decision over probe samples; `guard` is the edge that samples the
live service, rolls back on a failed verdict and records the reason. A check that itself
breaks only warns: the release stays in place (fail open). Patience matters: the service is
ready (health, MCP) long before its stores are, so the window is measured in minutes, and a
failure is a service that never answers, hangs after answering, or restarts under us.
"""

from __future__ import annotations

import copy
import http.client
import json
import time
from collections.abc import Callable
from pathlib import Path
from urllib.parse import urlsplit

WINDOW_S = 300.0      # no healthy verdict inside this long means roll back
SOAK_S = 120.0        # a healthy verdict needs this long of observation first
NEED_OK = 6           # trailing consecutive good samples
MAX_FAIL_STREAK = 6   # trailing consecutive bad samples after having been ready
INTERVAL_S = 5.0


def evaluate(samples: list[dict], *, window_s: float = WINDOW_S, soak_s: float = SOAK_S,
             need_ok: int = NEED_OK, max_fail_streak: int = MAX_FAIL_STREAK) -> tuple[str, str]:
    """Pure. samples: [{t, ok, restarted}] oldest first. Returns (verdict, reason)
    with verdict in healthy | wait | rollback."""
    if not samples:
        return "wait", "no_samples"
    if any(s.get("restarted") for s in samples):
        return "rollback", "service_restarted"
    ok_streak = fail_streak = 0
    for s in reversed(samples):
        if s["ok"] and not fail_streak:
            ok_streak += 1
        elif not s["ok"] and not ok_streak:
            fail_streak += 1
        else:
            break
    elapsed = samples[-1]["t"] - samples[0]["t"]
    ever_ok = any(s["ok"] for s in samples)
    if ever_ok and fail_streak >= max_fail_streak:
        return "rollback", "hang_after_ready"
    if ok_streak >= need_ok and elapsed >= soak_s:
        return "healthy", "ok"
    if elapsed >= window_s:
        return "rollback", "not_ready_within_window" if not ever_ok else "unstable_within_window"
    return "wait", "observing"


def health_ok(port: int, timeout: float = 3.0) -> bool:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        connection.request("GET", "/health")
        return connection.getresponse().status == 200
    except (OSError, http.client.HTTPException):
        return False
    finally:
        connection.close()


def sample_once(expected: tuple[int, str], *, generation: Callable, mcp_ready: Callable,
                port: int, origin: str, now: Callable[[], float]) -> dict:
    gen = generation()
    restarted = gen is not None and gen != expected
    ok = (gen == expected) and health_ok(port) and mcp_ready(port, origin, 3.0)
    return {"t": now(), "ok": bool(ok), "restarted": restarted}


def observe(take: Callable[[], dict], *, sleep: Callable[[float], None] = time.sleep,
            interval_s: float = INTERVAL_S, **limits) -> tuple[str, str, list[dict]]:
    """Sample until the verdict is final. Effects only through `take` and `sleep`."""
    samples: list[dict] = []
    while True:
        samples.append(take())
        verdict, reason = evaluate(samples, **limits)
        if verdict != "wait":
            return verdict, reason, samples
        sleep(interval_s)


def guard(result: dict, args, rollback_apply: Callable, mcp_ready: Callable, active_generation: Callable,
          *, default_origin: str = "https://agent.bezrabotnyi.com", sleep: Callable = time.sleep,
          now: Callable[[], float] = time.monotonic, **limits) -> dict:
    if (getattr(args, "rollback", False) or getattr(args, "same_revision_config", False)
            or result.get("state") != "completed" or "pid" not in result):
        return result
    try:
        catalog = Path(args.fleet_dir).expanduser().resolve()
        binary = catalog / "releases" / args.sha / "herder-http"
        expected = (int(result["pid"]), str(result["invocation"]))
        origin = (args.public_origin or default_origin).rstrip("/")
        port = args.port
        urlsplit(origin)
        take = lambda: sample_once(expected, generation=lambda: active_generation(args.unit, binary),
                                   mcp_ready=mcp_ready, port=port, origin=origin, now=now)
        verdict, reason, samples = observe(take, sleep=sleep, **limits)
    except Exception as error:  # the check broke, not the release: warn and keep it
        return {**result, "post_check": {"state": "check_failed", "warning": f"{type(error).__name__}: {error}"}}
    note = {"state": verdict, "reason": reason, "samples": len(samples),
            "observed_s": round(samples[-1]["t"] - samples[0]["t"], 1),
            "session_read": "skipped_requires_auth"}
    if verdict == "healthy":
        return {**result, "post_check": note}
    undo = copy.copy(args)
    undo.rollback, undo.sha, undo.previous_sha = True, args.previous_sha, args.sha
    undo.chatgpt_runner, undo.expect_missing = None, []
    record = {"failed_sha": args.sha, "rolled_back_to": args.previous_sha, **note}
    try:
        rolled = rollback_apply(undo)
        record["rollback"] = {"state": rolled.get("state"), "pid": rolled.get("pid")}
        outcome = "rolled_back"
    except Exception as error:
        record["rollback"] = {"state": "failed", "error": f"{type(error).__name__}: {error}"}
        outcome = "rollback_failed"
    try:
        receipts = Path(args.fleet_dir).expanduser().resolve() / "ci-receipts"
        receipts.mkdir(exist_ok=True)
        (receipts / f"{args.sha}.post-check.json").write_text(json.dumps(record, indent=2, sort_keys=True) + "\n")
    except OSError:
        pass
    raise RuntimeError(f"post_rollout_check_{outcome}: {json.dumps(record, sort_keys=True)}")
