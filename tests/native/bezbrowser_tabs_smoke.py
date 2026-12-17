#!/usr/bin/env python3
"""Tab-limit scenarios through herder's bezbrowser transport and the fake bezbrowser.

The ChatGPT profile holds at most 8 tabs (tab_capacity.rs). A full profile must
fail open, in this order: evict herder's own finished tab, else wait for a
herder lease to clear (up to 60 s), else ask the owner (`tab_limit::ask`).

Phases (each starts its own fixture and owner):
  evict       three foreign leased tabs and the fixture tab; herder's fifth chat
              evicts its oldest finished tab, and the chat still completes.
  wait        seven herder-owned live leases and one that expires after 4 s; the
              create waits for the expiry, makes room and completes.
  ask_manual  seven foreign leases: nothing herder owns can free a slot, so the
              owner is asked at once.
  ask_wait    seven herder-owned live leases that never clear: the owner is asked
              after the 60 s wait.

Holds are opened by fake_bezbrowser.mjs --hold-tabs, so they are real chatgpt.com
tabs in the profile. Every phase checks the tab count in the audit: never above 8.
"""
import argparse
import json
from pathlib import Path
import shutil
import sys
import tempfile
import time
from contextlib import ExitStack

from ahap_opencode_stand import inline_client_meta, persist_evidence, wait_task
from browser_adapter_smoke import INSTANCE, PROMPT, check, exact, mcp_content
from bezbrowser_smoke import (
    BROWSER_ID, HERE, ACCOUNT_ID, owner_profile, start_fixture, start_owner, transcript,
    with_fixture_snapshot, write_private,
)

LIMIT = 8
HOUR_MS = 60 * 60 * 1000
FOREIGN = [f"f000000{i}-0000-4000-8000-00000000000{i}" for i in range(3)]
HOME = "https://chatgpt.com/"


def write_config(protected, setup, audit, holds):
    cdp = setup["env"]["AHAP_BROWSER_CDP_WS_URL"]
    context = setup["env"]["AHAP_BROWSER_CDP_CONTEXT_ID"]
    config = protected / "bezbrowser.json"
    write_private(config, {
        "browser_id": BROWSER_ID,
        "client_id": "herder-browser",
        "stdio_command": [shutil.which("node"), str(HERE / "fake_bezbrowser.mjs"),
                          "--cdp", cdp, "--context", context, "--browser-id", BROWSER_ID,
                          "--account-id", ACCOUNT_ID, "--audit", str(audit),
                          "--hold-tabs", json.dumps(holds, separators=(",", ":"))],
    })
    return config


def audit_records(audit):
    lines = [json.loads(line) for line in audit.read_text().splitlines() if line.strip()]
    return lines


def tool_records(audit):
    return [line for line in audit_records(audit) if "tool" in line]


def max_open(audit):
    counts = [r["open"] for r in tool_records(audit)]
    check(counts, "audit recorded no tab counts")
    return max(counts)


# A create that waits for a lease holds its request open past the default RPC timeout (15 s).
CREATE_TIMEOUT = 150


def create_session(rpc, key, prompt=PROMPT):
    args = {"instance_ref": INSTANCE, "request_key": key, "prompt": prompt}
    reply = rpc.request("tools/call", {"_meta": inline_client_meta(), "name": "session_create", "arguments": args},
                        timeout=CREATE_TIMEOUT)
    task_id = reply.get("taskId")
    check(task_id, f"session_create missing task: {reply}")
    return wait_task(rpc, task_id, timeout=CREATE_TIMEOUT)


def closes(audit):
    return [r for r in tool_records(audit) if r["tool"] == "browser_tabs" and r["action"] == "close" and r["ok"]]


def herder_creates(audit):
    return [r for r in tool_records(audit)
            if r["tool"] == "browser_tabs" and r["action"] == "create" and r["ok"]]


def run_scenario(stack, bins, home, case, holds, body):
    fixture, setup = start_fixture(stack, home, case)
    return with_fixture_snapshot(fixture, lambda: body(stack, bins, home, case, setup, holds))


def start_with_holds(stack, bins, home, case, setup, holds):
    audit = case / "bezbrowser-audit.jsonl"
    protected = home / "bezbrowser"
    protected.mkdir(mode=0o700)
    config = write_config(protected, setup, audit, holds)
    rpc = start_owner(stack, bins, home, owner_profile(bins, home, setup, config))
    return rpc, audit


def eviction_body(stack, bins, home, case, setup, holds):
    rpc, audit = start_with_holds(stack, bins, home, case, setup, holds)
    sessions = []
    for i in range(5):
        task = create_session(rpc, f"evict-{i}", f"{PROMPT} {i}")
        check(task["status"] == "completed" and not task["result"].get("isError"),
              f"chat {i} failed: {json.dumps(task, ensure_ascii=False)[:1200]}")
        sessions.append(mcp_content(task["result"])["create"]["session_ref"])
    last = transcript(rpc, sessions[-1])
    exact([role for _, role, _ in last], ["user", "assistant"], "last chat transcript roles")
    peak = max_open(audit)
    check(peak <= LIMIT, f"profile reached {peak} tabs, above the limit of {LIMIT}")
    evicted = closes(audit)
    check(evicted, "no tab was closed: the fifth chat should have evicted a finished one")
    creates = {r["tabId"] for r in herder_creates(audit)}
    closed = {r["tabId"] for r in evicted}
    check(1 not in closed, "the fixture tab was closed")
    check(closed <= creates, f"a tab herder did not create was closed: {sorted(closed - creates)}")
    rpc.close()
    return {"chats": len(sessions), "peak_tabs": peak, "evicted_tabs": sorted(closed)}


def wait_body(stack, bins, home, case, setup, holds):
    rpc, audit = start_with_holds(stack, bins, home, case, setup, holds)
    started = time.monotonic()
    task = create_session(rpc, "wait-0")
    elapsed = time.monotonic() - started
    check(task["status"] == "completed" and not task["result"].get("isError"),
          f"create after the lease expired failed: {json.dumps(task, ensure_ascii=False)[:1200]}")
    session = mcp_content(task["result"])["create"]["session_ref"]
    exact([role for _, role, _ in transcript(rpc, session)], ["user", "assistant"], "transcript roles")
    peak = max_open(audit)
    check(peak <= LIMIT, f"profile reached {peak} tabs, above the limit of {LIMIT}")
    check(elapsed < 60, f"create waited {elapsed:.1f}s, the lease expired after 4s")
    rpc.close()
    return {"elapsed_s": round(elapsed, 1), "peak_tabs": peak, "closed": sorted(r["tabId"] for r in closes(audit))}


def ask_body(stack, bins, home, case, setup, holds):
    rpc, audit = start_with_holds(stack, bins, home, case, setup, holds)
    started = time.monotonic()
    task = create_session(rpc, "ask-0")
    elapsed = time.monotonic() - started
    rpc.close()
    (case / "ask-task.json").write_text(json.dumps(task, ensure_ascii=False, indent=2))
    peak = max_open(audit)
    check(peak <= LIMIT, f"profile reached {peak} tabs, above the limit of {LIMIT}")
    error = json.dumps(task, ensure_ascii=False)
    check("ask" in error, f"owner was not asked: {error[:1200]}")
    return {"elapsed_s": round(elapsed, 1), "peak_tabs": peak}


def phase_holds(name):
    if name == "evict":
        return [{"url": f"https://chatgpt.com/c/{fid}", "owner": "foreign-holder", "ttlMs": HOUR_MS}
                for fid in FOREIGN]
    if name == "wait":
        live = [{"url": HOME, "owner": "herder-chatgpt", "ttlMs": HOUR_MS} for _ in range(6)]
        return live + [{"url": HOME, "owner": "herder-chatgpt", "ttlMs": 4000}]
    if name == "ask_manual":
        return [{"url": HOME, "owner": "foreign-holder", "ttlMs": HOUR_MS} for _ in range(7)]
    if name == "ask_wait":
        return [{"url": HOME, "owner": "herder-chatgpt", "ttlMs": HOUR_MS} for _ in range(7)]
    raise ValueError(name)


BODIES = {
    "evict": eviction_body,
    "wait": wait_body,
    "ask_manual": ask_body,
    "ask_wait": ask_body,
}


def keep_capacity_logs(home, case):
    # herder writes one line per close decision to tab-capacity.log under its home.
    for log in home.rglob("tab-capacity.log"):
        shutil.copy(log, case / "tab-capacity.log")


def run_phase(args, name, bins):
    case = args.output / name
    case.mkdir(mode=0o700)
    record = {"phase": name}
    try:
        with tempfile.TemporaryDirectory(prefix="herder-bezbrowser-", dir=Path.home()) as temp, ExitStack() as stack:
            try:
                record.update(run_scenario(stack, bins, Path(temp), case, phase_holds(name), BODIES[name]))
                record["status"] = "PASS"
            finally:
                keep_capacity_logs(Path(temp), case)
    except Exception as error:
        record.update(status="FAIL", error=str(error))
    finally:
        persist_evidence(case / "receipt.json", record)
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="fresh receipt directory")
    parser.add_argument("--phase", action="append", choices=sorted(BODIES),
                        help="run only these phases (default: all, in order)")
    args = parser.parse_args()
    names = ["herder-browser", "herder_native_stdio", "ahap-owner-bootstrap"]
    args.bin_dir = args.bin_dir.resolve(strict=True)
    bins = {name: (args.bin_dir / name).resolve(strict=True) for name in names}
    args.output = args.output.resolve()
    args.output.mkdir(mode=0o700, parents=True)
    results = []
    for name in args.phase or list(BODIES):
        result = run_phase(args, name, bins)
        results.append(result)
        print(json.dumps(result, sort_keys=True), flush=True)
    persist_evidence(args.output / "summary.json", {"phases": results})
    return 0 if all(r["status"] == "PASS" for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
