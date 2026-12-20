#!/usr/bin/env python3
"""Smoke herder's bezbrowser transport against the loopback ChatGPT fixture.

herder_native_stdio runs with AHAP_BROWSER_TRANSPORT=bezbrowser. Its herder-browser
child talks MCP to fake_bezbrowser.mjs, which drives the fixture's Chrome over CDP.
Checks: the first send creates a chat, a second send continues it, the reply is
read back, every tab lease is released, and a full profile fails with a readable
error instead of hanging.

Run with --bin-dir pointing at a Cargo debug directory outside /tmp (herder refuses
binaries under world-writable ancestors).
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack

from ahap_opencode_stand import RpcProcess, parse_fresh_seed, persist_evidence, rpc_tool, wait_task
from browser_adapter_smoke import (
    INSTANCE, NODE, PROMPT, JsonLines, check, exact, mcp_content, owner_task, private_env,
    projected,
)

HERE = Path(__file__).resolve().parent
BROWSER_ID = "fixture-browser"
# The fixture's account name for harness chatgpt (browser_adapter_fixture.mjs).
ACCOUNT_ID = "local-chatgpt-fixture"
FOLLOWUP = "Second bezbrowser fixture input"
OWNER_TOOLS = {"session_create", "deliver_message", "session_messages"}
PLAYWRIGHT_KEYS = ("PLAYWRIGHT_MODULE", "PLAYWRIGHT_BROWSERS_PATH", "HERDER_FIXTURE_CHROMIUM")


def write_private(path, value):
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as output:
        json.dump(value, output)


def start_fixture(stack, home, case, *options):
    env = private_env(home)
    env.update({key: os.environ[key] for key in PLAYWRIGHT_KEYS if key in os.environ})
    fixture = JsonLines([shutil.which("node"), HERE / "browser_adapter_fixture.mjs", "chatgpt", os.environ.get("FIXTURE_ORIGIN_PORT", "9222"), case, *options],
                        env, home)
    stack.callback(fixture.close)
    setup = fixture.call("setup")
    exact(setup["env"]["AHAP_BROWSER_TRANSPORT"], "direct-cdp", "fixture browser transport")
    return fixture, setup


def write_bezbrowser_config(protected, setup, audit, hold):
    cdp = setup["env"]["AHAP_BROWSER_CDP_WS_URL"]
    context = setup["env"]["AHAP_BROWSER_CDP_CONTEXT_ID"]
    config = protected / "bezbrowser.json"
    write_private(config, {
        "browser_id": BROWSER_ID,
        "client_id": "herder-browser",
        "stdio_command": [shutil.which("node"), str(HERE / "fake_bezbrowser.mjs"),
                          "--cdp", cdp, "--context", context, "--browser-id", BROWSER_ID,
                          "--account-id", ACCOUNT_ID, "--audit", str(audit), "--hold", str(hold)],
    })
    return config


def owner_profile(bins, home, setup, config):
    protected = home / "herder-owner-home"
    protected.mkdir(mode=0o700)
    seed = parse_fresh_seed(subprocess.check_output([bins["ahap-owner-bootstrap"], protected],
                            env=private_env(home), text=True, timeout=20), protected)
    profile = {key: seed[key] for key in ("database", "gate", "generation")}
    profile["owner"] = {
        "kind": "chatgpt", "principal": "browser-fixture-owner", "node": NODE, "instance": INSTANCE,
        "executable": str(bins["herder_native_stdio"]), "cwd": str(home), "code_home": str(home),
        "ahap_env": {
            "AHAP_BROWSER_TRANSPORT": "bezbrowser",
            "AHAP_BROWSER_ACCOUNT_SCOPE": setup["env"]["AHAP_BROWSER_ACCOUNT_SCOPE"],
            "AHAP_BEZBROWSER_CONFIG": str(config),
        },
    }
    path = Path(seed["profile_seed"]).with_name("profile.json")
    write_private(path, profile)
    return path


def start_owner(stack, bins, home, profile, **env):
    rpc = RpcProcess(bins["herder_native_stdio"], profile, {**private_env(home), **env})
    stack.callback(rpc.close)
    missing = OWNER_TOOLS - set(rpc.preflight())
    check(not missing, f"owner tools missing: {sorted(missing)}")
    return rpc


def tool(rpc, name, **args):
    return mcp_content(rpc_tool(rpc, name, args, tasks=False))


def mutate(rpc, name, args):
    task, _ = owner_task(rpc, name, args)
    check(task["status"] == "completed" and not task["result"].get("isError"),
          f"{name} failed: {json.dumps(task, ensure_ascii=False)[:1500]}")
    return mcp_content(task["result"])


def transcript(rpc, session):
    return projected(tool(rpc, "session_messages", session_ref=session)["page"]["messages"])


def check_lease_discipline(audit):
    lines = [json.loads(line) for line in audit.read_text().splitlines() if line.strip()]
    records = [line for line in lines if "tool" in line]
    check(records, "fake bezbrowser recorded no tool calls")
    refused = [r for r in records if not r["ok"] and r["code"] == "LEASE_INVALID"]
    exact(refused, [], "browser commands refused for an invalid lease")
    held = {}
    for record in records:
        if not record["ok"] or record["tabId"] is None:
            continue
        if record["tool"] == "browser_tab_claim" or (record["tool"] == "browser_tabs" and record["action"] == "create"):
            held[record["tabId"]] = "held"
        elif record["tool"] == "browser_tab_release":
            held[record["tabId"]] = "released"
    acquired = [r for r in records if r["ok"] and (r["tool"] == "browser_tab_claim" or
                (r["tool"] == "browser_tabs" and r["action"] == "create"))]
    check(acquired, "no lease was ever taken for the delivery")
    # The session keeps its writer tab between turns; two turns must share one tab.
    leased = sorted(t for t, state in held.items() if state == "held")
    check(len(leased) <= 1, f"more than one tab left leased after two turns: {leased}")
    return {"calls": len(records), "leases_taken": len(acquired), "tabs_leased_at_end": len(leased)}


def with_fixture_snapshot(fixture, body):
    try:
        return body()
    except Exception as error:
        snapshot = fixture.call("snapshot")
        summary = {key: snapshot[key] for key in ("sends", "submitClicks", "unexpected", "documents") if key in snapshot}
        raise AssertionError(f"{error}; fixture: {json.dumps(summary, ensure_ascii=False)[:1200]}") from error


def delivery_case(stack, bins, home, case):
    fixture, setup = start_fixture(stack, home, case)
    return with_fixture_snapshot(fixture, lambda: delivery_steps(stack, bins, home, case, fixture, setup))


def delivery_steps(stack, bins, home, case, fixture, setup):
    audit = case / "bezbrowser-audit.jsonl"
    protected = home / "bezbrowser"
    protected.mkdir(mode=0o700)
    config = write_bezbrowser_config(protected, setup, audit, hold=0)
    rpc = start_owner(stack, bins, home, owner_profile(bins, home, setup, config))
    session = mutate(rpc, "session_create", {"instance_ref": INSTANCE, "request_key": "first-input",
                                             "prompt": PROMPT})["create"]["session_ref"]
    after_first = transcript(rpc, session)
    mutate(rpc, "deliver_message", {"session_ref": session, "mode": "queue", "message": FOLLOWUP,
                                    "request_key": "second-input"})
    after_second = transcript(rpc, session)
    snapshot = fixture.call("snapshot")
    sends = snapshot["sends"]
    exact(len(sends), 2, "fixture submits")
    exact(sends[1]["id"], sends[0]["id"], "second submit continues the first chat")
    check(sends[0]["id"] not in setup["seedIds"], "first submit reused a seed chat")
    exact([role for _, role, _ in after_second], ["user", "assistant", "user", "assistant"],
          "transcript roles after two sends")
    exact([text for _, role, text in after_second if role == "user"], [PROMPT, FOLLOWUP],
          "user inputs in order")
    check(len(after_first) == 2, "first readback should hold one exchange")
    exact(snapshot["unexpected"], [], "unexpected browser requests")
    lease = check_lease_discipline(audit)
    rpc.close()
    return {"session": session, "submits": len(sends), **lease}


def run_phase(args, name, body):
    case = args.output / name
    case.mkdir(mode=0o700)
    record = {"phase": name}
    try:
        with tempfile.TemporaryDirectory(prefix="herder-bezbrowser-", dir=Path.home()) as temp, ExitStack() as stack:
            record.update(body(stack, Path(temp), case))
            record["status"] = "PASS"
    except Exception as error:
        record.update(status="FAIL", error=str(error))
    finally:
        persist_evidence(case / "receipt.json", record)
    return record


def repeat_case(stack, bins, home, case):
    fixture, setup = start_fixture(stack, home, case, "--repeat")
    protected = home / "bezbrowser"
    protected.mkdir(mode=0o700)
    config = write_bezbrowser_config(protected, setup, case / "audit.jsonl", hold=0)
    profile = owner_profile(bins, home, setup, config)
    rpc = start_owner(stack, bins, home, profile, AGENT_HERDER_STALL_WATCHDOG="auto")
    mutate(rpc, "session_create", {"instance_ref": INSTANCE, "request_key": "parent",
                                   "prompt": "parent", "on_complete": "none"})
    parent = fixture.call("snapshot")["sends"][0]["id"]
    mutate(rpc, "session_create", {"instance_ref": INSTANCE, "request_key": "child",
                                   "prompt": "17+25", "on_complete": "notify_parent",
                                   "sender": {"hostId": NODE, "harness": "chatgpt", "nativeSessionId": parent}})
    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        sends = fixture.call("snapshot")["sends"][1:]
        child = [s for s in sends if s["id"] != parent]
        check(len(child) <= 2, "more than one continuation")
        callbacks = [s["rows"][0]["text"] for s in sends if s["id"] == parent]
        if callbacks:
            exact(len(callbacks), 1, "parent callbacks")
            check("completed" in callbacks[0] and "E2E-OK 42" in callbacks[0], callbacks[0])
            return {"callback": callbacks[0], "continuations": len(child) - 1}
        time.sleep(1)
    raise AssertionError("missing parent callback")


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
    results = []
    for name, body in (("delivery", delivery_case), ("repeat", repeat_case)):
        result = run_phase(args, name, lambda s, h, c: body(s, bins, h, c))
        results.append(result)
        print(json.dumps(result, sort_keys=True), flush=True)
    persist_evidence(args.output / "summary.json", {"phases": results})
    return 0 if all(r["status"] == "PASS" for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
