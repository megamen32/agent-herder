"""Shared recovery cases for disposable extension and bezbrowser browser fixtures."""
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import time

from ahap_opencode_stand import persist_evidence, rpc_tool
from v1_codex_stand import receipt_reference

def configure_bezbrowser(home, case, setup):
    from bezbrowser_smoke import write_bezbrowser_config
    from browser_adapter_smoke import exact
    exact(setup["env"]["AHAP_BROWSER_TRANSPORT"], "direct-cdp", "isolated fixture transport")
    protected = home / "bezbrowser"
    protected.mkdir(mode=0o700)
    flags = protected / "flags"
    flags.mkdir(mode=0o700)
    config = write_bezbrowser_config(protected, setup, case / "bezbrowser-audit.jsonl", 0, flags)
    setup["bezbrowser_flags"] = flags
    setup["env"] = {"AHAP_BROWSER_TRANSPORT": "bezbrowser",
                    "AHAP_BROWSER_ACCOUNT_SCOPE": setup["env"]["AHAP_BROWSER_ACCOUNT_SCOPE"],
                    "AHAP_BEZBROWSER_CONFIG": str(config)}


def recovery_case(fixture, setup, seed, refs, tool, rpc, start, activation, scenario, record):
    from browser_adapter_smoke import check, exact, mcp_content
    flags = setup.get("bezbrowser_flags")
    route, protected = setup["seedIds"]
    stop = tool("session_stop", session_ref=refs[1], request_key="fixture-explicit-stop")
    exact(stop["hold"], "active", "HumanStop before failure")
    failure = fixture.call("failedTurn", {"id": route})
    fixture.call("failedTurn", {"id": protected})
    exact(failure["httpStatus"], 429, "fake provider terminal status")
    if scenario == "failed-retry":
        fixture.call("failNext")
    if scenario == "lost-receipt":
        fixture.call("withholdReceipt", {"enabled": True})
    if scenario == "lost-ack":
        if flags:
            (flags / "lose-click-ack").touch(mode=0o600)
        else:
            fixture.call("loseExtensionAck")
    if scenario == "stale":
        fixture.call("supersedeOnInput", {"id": route})

    rpc.close()
    persist_evidence(activation, True)
    active = start()

    def rows():
        with closing(sqlite3.connect(Path(seed["database"]).as_uri() + "?mode=ro", uri=True)) as db:
            return db.execute(
                """SELECT i.request_key, i.state, i.native_receipt, i.target
                   FROM intents i WHERE request_key GLOB 'chatgpt-recovery:*'"""
            ).fetchall()

    expected = {"lost-receipt": "unknown", "lost-ack": "unknown", "stale": "rejected"}.get(scenario, "confirmed")
    deadline = time.monotonic() + (220 if flags and scenario == "lost-receipt" else 70)
    while time.monotonic() < deadline:
        observed = rows()
        if len(observed) == 1 and observed[0][1] == expected:
            break
        time.sleep(0.2)
    else:
        active.close()
        record["owner_stderr"] = active.process.stderr.read(4096)
        raise RuntimeError(f"browser recovery did not reach {expected}: {rows()}")
    key, state, receipt, target = observed[0]
    exact(target, refs[0], "recovery addressed the exact Rust session")
    check(key.endswith(":primary"), "browser recovery staged more than one attempt")
    snapshot = fixture.call("snapshot")
    if scenario == "stale":
        check(snapshot["superseded"], "the fixture did not add a newer input during recovery")
        exact(snapshot["sends"], [], "newer input allowed a recovery submit")
        exact(snapshot["submitClicks"], 0, "newer input allowed a recovery click")
        record.update(failed_turn=failure, recovery_state=state, protected_sends=0)
        return
    if flags:
        # A click acknowledgement may be lost before the page's async POST finishes.
        deadline = time.monotonic() + 10
        while not snapshot["sends"] and time.monotonic() < deadline:
            time.sleep(0.1)
            snapshot = fixture.call("snapshot")
    [sent] = snapshot["sends"]
    exact(sent["addressed"], route, "same provider chat")
    check(sent["rows"][0]["text"].startswith("Продолжай"), "unexpected recovery text")
    if expected == "confirmed":
        native = json.loads(receipt)["native_id"]
        exact(receipt_reference(native), ("message", sent["rows"][0]["id"]), "native input receipt")
    if scenario == "failed-retry":
        exact(sent["rows"][1]["httpStatus"], 429, "same-route retry also failed")

    active.close()
    restarted = start()
    if scenario == "lost-ack" and flags:
        check((flags / "lost-click-ack").is_file(), "the accepted click's acknowledgement was not lost")
        record["state_after_lost_ack"] = state
        # No extension-side storage: read the exact accepted native message, but do
        # not turn an ambiguous recovery attempt into permission to send again.
        reply = mcp_content(rpc_tool(restarted, "session_messages", {"session_ref": refs[0]}, tasks=False))
        accepted = sent["rows"][0]
        matches = [row for row in reply["page"]["messages"] if row["id"] == accepted["id"]]
        exact([(row["role"], row["text"]) for row in matches], [("user", accepted["text"])],
              "exact native message after lost click acknowledgement and restart")
        record["observed_native_id_after_restart"] = accepted["id"]
    elif scenario == "lost-ack":
        record["state_after_lost_ack"] = state
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            reconciled = rows()
            if len(reconciled) == 1 and reconciled[0][1] == "confirmed":
                break
            time.sleep(0.2)
        else:
            raise AssertionError(f"lost extension ACK did not reconcile: {rows()}")
        [row] = reconciled
        exact((row[0], row[3]), (key, target), "same recovery attempt after reconnect")
        native = json.loads(row[2])["native_id"]
        exact(receipt_reference(native), ("message", sent["rows"][0]["id"]), "reconciled extension receipt")
        state = "confirmed"
        observed = reconciled
    # Prove one full recovery scan on the replacement owner.
    time.sleep(32)
    check(restarted.process.poll() is None, "owner exited after restart")
    exact(rows(), observed, "restart changed the attempt ledger")
    exact(fixture.call("snapshot")["sends"], [sent], "restart or HumanStop produced another send")
    record.update(failed_turn=failure, recovery_state=state,
                  native_receipt_id=sent["rows"][0]["id"], protected_sends=0)
