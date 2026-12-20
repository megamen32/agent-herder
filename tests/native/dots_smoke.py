#!/usr/bin/env python3
"""Smoke herder's ChatGPT Dots against the fake Dot of the loopback ChatGPT fixture.

The fixture runs with --dots (fixture_dots.mjs): the account has one Dot whose page is
/dots/<64 hex>~<32 hex>, like pro100 on 20.12.2026. herder-browser runs on the
bezbrowser transport (fake_bezbrowser.mjs), as in production. Over AHAP it must list
the Dot as a session, read its room by author, send one message into the Dot page
(past somebody's draft, which it must save and put back),
return the room's own message id as the receipt, and read the Dot's reply back.
Usage mirrors bezbrowser_smoke.py; --output must not exist.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
from contextlib import ExitStack

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from ahap_opencode_stand import persist_evidence
from bezbrowser_smoke import PLAYWRIGHT_KEYS, write_bezbrowser_config
from browser_adapter_smoke import INSTANCE, NODE, JsonLines, check, exact, private_env

DOT_SESSION = "dot_" + "0123456789abcdef" * 4 + "_" + "fedcba9876543210" * 2  # DOT_TBO in fixture_dots.mjs
FIRST = "Fixture Dot, are you there?"
TEXT = "Dot smoke: one message from herder"
DRAFT = "somebody's unsent words"


def texts(rows):
    return [(row.get("role"), next((p.get("text") for p in row.get("content", []) if p.get("type") == "text"), row.get("text")))
            for row in rows]


def run(bins, output):
    output.mkdir(mode=0o700, parents=True)
    record = {"phase": "fixture", "status": "FAIL"}
    rpc = None
    with tempfile.TemporaryDirectory(prefix="herder-dots-", dir=Path.home()) as temp, ExitStack() as stack:
        home = Path(temp)
        env = private_env(home)
        env.update({key: os.environ[key] for key in PLAYWRIGHT_KEYS if key in os.environ})
        case = output / "chatgpt-dots"
        case.mkdir(mode=0o700)
        fixture = JsonLines([shutil.which("node"), HERE / "browser_adapter_fixture.mjs", "chatgpt",
                             os.environ.get("FIXTURE_ORIGIN_PORT", "9222"), str(case), "--dots"], env, home)
        stack.callback(fixture.close)
        try:
            setup = fixture.call("setup")
            record.update(chrome=setup["version"], phase="start herder")
            protected = home / "bezbrowser"
            protected.mkdir(mode=0o700)
            config = write_bezbrowser_config(protected, setup, case / "bezbrowser-audit.jsonl", hold=0)
            rpc = JsonLines([bins["herder-browser"], "--harness", "chatgpt", "--node", NODE, "--instance", INSTANCE],
                            {**private_env(home), "AHAP_BROWSER_TRANSPORT": "bezbrowser",
                             "AHAP_BROWSER_ACCOUNT_SCOPE": setup["env"]["AHAP_BROWSER_ACCOUNT_SCOPE"],
                             "AHAP_BEZBROWSER_CONFIG": str(config)}, home)
            stack.callback(rpc.close)
            exact(rpc.call("initialize", {"harness": "chatgpt", "ahapVersion": "0.1"})["harness"], "chatgpt", "harness")
            rpc.call("init")
            # herder's home tab comes with its first draft (reads and listings only use an open one).
            rpc.call("createSession", {"options": {"name": "Dot smoke home", "cwd": str(home)}})
            session = "chatgpt::" + DOT_SESSION
            record["phase"] = "read the room"
            before = texts(rpc.call("getSessionMessages", {"id": session, "limit": 20}))
            exact(before, [("user", FIRST), ("assistant", "Dot heard: " + FIRST)], "room transcript by author")
            record["phase"] = "list the Dot"
            ids = [row["id"] for row in rpc.call("listSessions", {"options": {"limit": 20}})]
            record["sessions"] = ids
            check(session in ids, f"the Dot is not listed: {ids}")
            record["phase"] = "send into the Dot page past somebody's draft"
            fixture.call("dotDraft", {"text": DRAFT})
            sent = rpc.call("sendMessage", {"id": session, "options": {"queue": True, "activeTurnOnly": False,
                                                                       "message": TEXT, "inputId": "dot-smoke-1"}})
            record["sent"] = sent
            # The room's own row is the receipt: an "unknown" send would leave callers guessing.
            check(sent.get("ok") is True, f"the send was not confirmed by its row in the room: {sent}")
            snapshot = fixture.call("snapshot")
            exact(snapshot["dots"]["sends"], [TEXT], "messages the Dot page received")
            for _ in range(30):  # the page reports its composer asynchronously
                if (snapshot["dots"]["editor"] or "").strip() == DRAFT:
                    break
                time.sleep(0.1)
                snapshot = fixture.call("snapshot")
            exact((snapshot["dots"]["editor"] or "").strip(), DRAFT, "the draft is back in the composer")
            record["phase"] = "read the reply"
            rows = rpc.call("getSessionMessages", {"id": session, "limit": 20})
            after = texts(rows)
            # herder confirms a delivery by finding its receipt id in a later read of the room.
            check(sent["nativeInputMessageId"] in [row.get("id") for row in rows],
                  f"the receipt {sent['nativeInputMessageId']} is not a message of the room")
            exact(after[-2:], [("user", TEXT), ("assistant", "Dot heard: " + TEXT)], "the send and the Dot's reply")
            exact(snapshot["unexpected"], [], "unexpected browser requests")
            record.update(status="PASS", phase="complete")
        except Exception as error:
            record.update(status="FAIL", error=str(error))
            if rpc is not None:
                rpc.process.terminate()
                record["herder_stderr"] = rpc.process.stderr.read()[-3000:]
            if fixture.process.poll() is None:
                snap = fixture.call("snapshot")
                record["fixture"] = {k: snap.get(k) for k in ("dots", "unexpected", "documents", "requests")}
        finally:
            persist_evidence(output / "receipt.json", record)
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="fresh receipt directory")
    args = parser.parse_args()
    bins = {"herder-browser": (args.bin_dir / "herder-browser").resolve(strict=True)}
    record = run(bins, args.output.resolve())
    print(json.dumps({k: record[k] for k in ("status", "phase", "error", "fixture", "herder_stderr") if k in record}, ensure_ascii=False), flush=True)
    return 0 if record["status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
