#!/usr/bin/env python3
"""Smoke the stall watchdog's observation through the bezbrowser transport.

Same stack as bezbrowser_smoke.py: herder_native_stdio with AHAP_BROWSER_TRANSPORT=bezbrowser,
its herder-browser child, and fake_bezbrowser.mjs over the loopback ChatGPT fixture.
The watchdog reads the page through `watchdogObserve`. The owner exposes that read as
`session_status` (observation_only export with statusOnly), so the RPC reaches the same
observer that the watchdog tick calls.

Phases:
- observed: a mounted, free tab. The read returns the cached assistant text and a
  settled status.
- unmounted: the fake hides every page from the tab list (flag file `hide-tabs`). The
  observer answers `no_mounted_tab`. The status must be a readable `unknown`, not a hang.
- scope_busy: the fake refuses every lease claim (flag file `busy`). The observer answers
  `read_failed`. The status must come back as a readable failure, not a hang.

The tick's fail-open decision (continue or ask after an unknown observation) runs in the
herder process, not through the RPC. It is covered by the Rust test
crates/herder/tests/canonical_waits_unobserved.rs.

Run with --bin-dir pointing at a Cargo debug directory outside /tmp, and --output at a
fresh directory.
"""
import argparse
import json
from pathlib import Path
import shutil
import sys
import time
from contextlib import ExitStack

from ahap_opencode_stand import persist_evidence, rpc_tool
from bezbrowser_smoke import (
    BROWSER_ID, ACCOUNT_ID, HERE, owner_profile, start_fixture, start_owner, with_fixture_snapshot,
    write_private,
)
from browser_adapter_smoke import INSTANCE, PROMPT, check, exact, private_env

UNKNOWN = "unknown"
READ_TIMEOUT_S = 90
REFUSAL_CODES = {"source_unavailable", "unavailable", "scope_unavailable", "store_unavailable"}


def write_config(protected, setup, audit, flags):
    cdp = setup["env"]["AHAP_BROWSER_CDP_WS_URL"]
    context = setup["env"]["AHAP_BROWSER_CDP_CONTEXT_ID"]
    config = protected / "bezbrowser.json"
    write_private(config, {
        "browser_id": BROWSER_ID,
        "client_id": "herder-browser",
        "stdio_command": [shutil.which("node"), str(HERE / "fake_bezbrowser.mjs"),
                          "--cdp", cdp, "--context", context, "--browser-id", BROWSER_ID,
                          "--account-id", ACCOUNT_ID, "--audit", str(audit), "--flag-dir", str(flags)],
    })
    return config


def set_flag(flags, name):
    (flags / name).touch(mode=0o600)


def create_chat(rpc, mutate):
    return mutate(rpc, "session_create", {"instance_ref": INSTANCE, "request_key": "watch-first-input",
                                          "prompt": PROMPT})["create"]["session_ref"]


def status_reply(rpc, session):
    started = time.monotonic()
    reply = rpc_tool(rpc, "session_status", {"session_ref": session}, tasks=False)
    elapsed = time.monotonic() - started
    check(elapsed < READ_TIMEOUT_S, f"session_status took {elapsed:.1f}s")
    return reply, elapsed


def refused_claims(audit):
    lines = [json.loads(line) for line in audit.read_text().splitlines() if line.strip()]
    return sum(1 for line in lines if line.get("tool") == "browser_tab_claim" and line.get("code") == "TAB_LEASED")


def settled_status_reply(rpc, session, deadline_s=15.0, pause_s=1.0):
    started = time.monotonic()
    while True:
        reply, _ = status_reply(rpc, session)
        # An accepted send with no answer yet is `running`; the settled status is the one with the answer.
        running = not reply.get("isError") and reply["structuredContent"].get("status") == "running"
        if (not reply.get("isError") and not running) or time.monotonic() - started > deadline_s:
            return reply, time.monotonic() - started
        time.sleep(pause_s)


def observed_case(stack, bins, home, case, mutate):
    fixture, setup = start_fixture(stack, home, case)
    return with_fixture_snapshot(fixture, lambda: observed_steps(stack, bins, home, case, fixture, setup, mutate))


def observed_steps(stack, bins, home, case, fixture, setup, mutate):
    protected = home / "bezbrowser"
    protected.mkdir(mode=0o700)
    flags = home / "flags"
    flags.mkdir(mode=0o700)
    config = write_config(protected, setup, case / "bezbrowser-audit.jsonl", flags)
    rpc = start_owner(stack, bins, home, owner_profile(bins, home, setup, config))
    session = create_chat(rpc, mutate)
    # The display read is cache-only: it answers once the page has re-fetched its history.
    reply, elapsed = settled_status_reply(rpc, session)
    # Expected: the watchdog sees the settled reply through the session's own writer tab.
    # Observed on this stack: the display read claims the tab without a lease, the writer
    # lease of the same owner refuses it (TAB_LEASED), so the read fails.
    refused = refused_claims(case / "bezbrowser-audit.jsonl")
    check(not reply.get("isError"),
          f"observed status is an error after {elapsed:.1f}s; TAB_LEASED claims refused: {refused}; "
          f"reply: {json.dumps(reply.get('structuredContent'), ensure_ascii=False)[:300]}")
    value = reply["structuredContent"]
    exact(value.get("status"), "idle", "observed status after a settled reply")
    check("cacheMiss" not in value, f"observed status carries a cache miss: {value.get('cacheMiss')}")
    check(bool(value.get("assistant")), f"observed status has no assistant text: {json.dumps(value, ensure_ascii=False)[:1400]}")
    snapshot = fixture.call("snapshot")
    exact(snapshot["unexpected"], [], "unexpected browser requests")
    rpc.close()
    return {"session": session, "status": value["status"], "elapsed_s": round(elapsed, 2)}


def unmounted_case(stack, bins, home, case, mutate):
    fixture, setup = start_fixture(stack, home, case)
    return with_fixture_snapshot(fixture, lambda: unmounted_steps(stack, bins, home, case, fixture, setup, mutate))


def unmounted_steps(stack, bins, home, case, fixture, setup, mutate):
    protected = home / "bezbrowser"
    protected.mkdir(mode=0o700)
    flags = home / "flags"
    flags.mkdir(mode=0o700)
    config = write_config(protected, setup, case / "bezbrowser-audit.jsonl", flags)
    rpc = start_owner(stack, bins, home, owner_profile(bins, home, setup, config))
    session = create_chat(rpc, mutate)
    set_flag(flags, "hide-tabs")
    reply, elapsed = status_reply(rpc, session)
    check(not reply.get("isError"), f"unmounted status is an error: {json.dumps(reply, ensure_ascii=False)[:800]}")
    value = reply["structuredContent"]
    exact(value.get("status"), UNKNOWN, "unmounted status")
    exact(value.get("cacheMiss"), "no_mounted_tab", "unmounted cache miss")
    snapshot = fixture.call("snapshot")
    exact(snapshot["unexpected"], [], "unexpected browser requests")
    rpc.close()
    return {"session": session, "status": value["status"], "cacheMiss": value["cacheMiss"],
            "elapsed_s": round(elapsed, 2)}


def busy_case(stack, bins, home, case, mutate):
    fixture, setup = start_fixture(stack, home, case)
    return with_fixture_snapshot(fixture, lambda: busy_steps(stack, bins, home, case, fixture, setup, mutate))


def busy_steps(stack, bins, home, case, fixture, setup, mutate):
    protected = home / "bezbrowser"
    protected.mkdir(mode=0o700)
    flags = home / "flags"
    flags.mkdir(mode=0o700)
    config = write_config(protected, setup, case / "bezbrowser-audit.jsonl", flags)
    rpc = start_owner(stack, bins, home, owner_profile(bins, home, setup, config))
    session = create_chat(rpc, mutate)
    set_flag(flags, "busy")
    reply, elapsed = status_reply(rpc, session)
    # Fail open: either a readable unknown status or a readable refusal, never a silent hang.
    if reply.get("isError"):
        code = reply.get("structuredContent", {}).get("code")
        check(code in REFUSAL_CODES, f"busy scope refusal has no readable code: {code!r}")
        outcome = {"refusal": code}
    else:
        value = reply["structuredContent"]
        exact(value.get("status"), UNKNOWN, "busy scope status")
        outcome = {"status": value["status"], "cacheMiss": value.get("cacheMiss")}
    snapshot = fixture.call("snapshot")
    exact(snapshot["unexpected"], [], "unexpected browser requests")
    rpc.close()
    return {"session": session, "elapsed_s": round(elapsed, 2), **outcome}


def run_phase(args, name, body):
    case = args.output / name
    case.mkdir(mode=0o700)
    record = {"phase": name}
    try:
        with ExitStack() as stack:
            temp = stack.enter_context(_temp_home())
            record.update(body(stack, Path(temp), case))
            record["status"] = "PASS"
    except Exception as error:
        record.update(status="FAIL", error=str(error))
    finally:
        persist_evidence(case / "receipt.json", record)
    return record


def _temp_home():
    import tempfile
    return tempfile.TemporaryDirectory(prefix="herder-bezbrowser-watch-", dir=Path.home())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="fresh receipt directory")
    args = parser.parse_args()
    names = ["herder-browser", "herder_native_stdio", "ahap-owner-bootstrap"]
    args.bin_dir = args.bin_dir.resolve(strict=True)
    bins = {name: (args.bin_dir / name).resolve(strict=True) for name in names}
    args.output = args.output.resolve()
    args.output.mkdir(mode=0o700, parents=True)
    phases = (
        ("observed", lambda s, h, c: observed_case(s, bins, h, c, mutate)),
        ("unmounted", lambda s, h, c: unmounted_case(s, bins, h, c, mutate)),
        ("scope_busy", lambda s, h, c: busy_case(s, bins, h, c, mutate)),
    )
    results = []
    for name, body in phases:
        result = run_phase(args, name, body)
        results.append(result)
        print(json.dumps(result, sort_keys=True), flush=True)
    persist_evidence(args.output / "summary.json", {"phases": results})
    return 0 if all(r["status"] == "PASS" for r in results) else 1


def mutate(rpc, name, args):
    from bezbrowser_smoke import mutate as bezbrowser_mutate
    return bezbrowser_mutate(rpc, name, args)


if __name__ == "__main__":
    sys.exit(main())
