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
from browser_adapter_smoke import INSTANCE, NODE, JsonLines, check, exact, private_env, input_files

TASK_SESSION = "chatgpt::dottask_" + "13579bdf02468ace" * 2  # DOT_TOPIC in fixture_dots.mjs
TASK_TEXT = "a word for the task"
DOT_SESSION = "dot_" + "0123456789abcdef" * 4 + "_" + "fedcba9876543210" * 2  # DOT_TBO in fixture_dots.mjs
FIRST = "Fixture Dot, are you there?"
# Live 26.12 (pro100): letters with markdown arrived, but the room drew them without their marks, the send was not
# recognised, and each held the profile's runner for the whole 20 s of the receipt.
TEXT = "Dot smoke: **one** message from `herder`, see https://a.example/b_c\n> 1. a quoted step"
DRAFT = "somebody's unsent words"


def texts(rows):
    return [(row.get("role"), next((p.get("text") for p in row.get("content", []) if p.get("type") == "text"), row.get("text")))
            for row in rows]


def run(bins, output, locale="en"):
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
                             os.environ.get("FIXTURE_ORIGIN_PORT", "9222"), str(case), "--dots-ru" if locale == "ru" else "--dots"], env, home)
        stack.callback(fixture.close)
        try:
            setup = fixture.call("setup")
            record.update(chrome=setup["version"], phase="start herder")
            protected = home / "bezbrowser"
            protected.mkdir(mode=0o700)
            config = write_bezbrowser_config(protected, setup, case / "bezbrowser-audit.jsonl", hold=0)
            def start():
                return JsonLines([bins["herder-browser"], "--harness", "chatgpt", "--node", NODE, "--instance", INSTANCE],
                            {**private_env(home), "AHAP_BROWSER_TRANSPORT": "bezbrowser",
                             "AHAP_BROWSER_ACCOUNT_SCOPE": setup["env"]["AHAP_BROWSER_ACCOUNT_SCOPE"],
                             "AHAP_BEZBROWSER_CONFIG": str(config)}, home)
            rpc = start()
            stack.callback(rpc.close)
            exact(rpc.call("initialize", {"harness": "chatgpt", "ahapVersion": "0.1"})["harness"], "chatgpt", "harness")
            rpc.call("init")
            # herder's home tab comes with its first draft (reads and listings only use an open one).
            rpc.call("createSession", {"options": {"name": "Dot smoke home", "cwd": str(home)}})
            session = "chatgpt::" + DOT_SESSION
            # Before the Dot page opens: the draft shows with the page, and the send later uses that same page.
            fixture.call("dotDraft", {"text": DRAFT})
            rpc.call("listSessions", {"options": {"limit": 20}})  # names the Dot
            record["phase"] = "list the Dot's task while no tab shows the Dot"
            row = None
            for _ in range(60):  # the look at the panel goes on behind the listing
                listed = rpc.call("listSessions", {"options": {"inventory": True}})
                row = next((row for row in listed if row["id"] == TASK_SESSION), None)
                if row:
                    break
                time.sleep(0.5)
            check(row, f"the task is not listed: {listed}")
            exact((row["title"], row["parentThreadId"], row["status"]), ("Fixture task", session, "unknown"), "the task under its Dot")
            record["phase"] = "read the room"
            rows = rpc.call("getSessionMessages", {"id": session, "limit": 30})
            before = texts(rows)
            history = [f"Fixture history {n}" for n in range(6, 20)] + [FIRST]
            exact(before, [(role, body) for text in history for role, body in [("user", text), ("assistant", "Dot heard: " + text)]], "30 room messages ascending by author")
            room = "0a1b2c3d4e5f60718293a4b5c6d7e8f9"
            exact([r["id"] for r in rows], [f"{room}~m{n:04d}" for n in range(11, 41)], "unique native room ids in ascending order")
            reads = fixture.call("snapshot")["dots"]["historyReads"]
            exact(reads[-2:], [{"before": None, "limit": 20}, {"before": room + "~m0021", "limit": 20}], "exact older GET despite null cursor fields")
            count = sum(r["before"] is not None for r in reads)
            exact(texts(rpc.call("getSessionMessages", {"id": session, "limit": 5})), before[-5:], "a sufficient first page is trimmed")
            exact(texts(rpc.call("getSessionMessages", {"id": session, "limit": 30})), before, "a repeated read shows the same room")
            exact(sum(r["before"] is not None for r in fixture.call("snapshot")["dots"]["historyReads"]), count, "no older GET for a sufficient first page or for what an earlier read has loaded")
            exact(rpc.call("getSession", {"id": session})["title"], "Dot", "room title")
            record["phase"] = "list the Dot"
            listed = rpc.call("listSessions", {"options": {"limit": 20}})
            ids = [row["id"] for row in listed]
            record["sessions"] = ids
            check(session in ids, f"the Dot is not listed: {ids}")
            exact(next(row["title"] for row in listed if row["id"] == session), "Dot", "listed room title")
            record["phase"] = "send into the Dot page past somebody's draft"
            sent = rpc.call("sendMessage", {"id": session, "options": {"queue": True, "activeTurnOnly": False,
                                                                       "message": TEXT, "inputId": "dot-smoke-1"}})
            record["sent"] = sent
            # The room's own row is the receipt: an "unknown" send would leave callers guessing.
            check(sent.get("ok") is True, f"the send was not confirmed by its row in the room: {sent}")
            steps = [line for line in (home / "native-diag.log").read_text().splitlines() if "Dot send steps" in line]
            record["steps"] = steps
            check(len(steps) == 1 and " receipt=" in steps[0] and "outcome=confirmed" in steps[0], f"the time of the steps is not in the log: {steps}")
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
            record["phase"] = "read the task"
            exact(texts(rpc.call("getSessionMessages", {"id": TASK_SESSION, "limit": 20})),
                  [("user", "Please fix it"), ("assistant", "On it")], "transcript of the task")
            record["phase"] = "read cached task and immediately send into the room"
            diag = home / "native-diag.log"
            measurements = []
            burst_started = time.monotonic()
            for _ in range(2):
                old_steps = [line for line in diag.read_text().splitlines() if "Dot task read steps ms:" in line]
                started = time.monotonic()
                exact(texts(rpc.call("getSessionMessages", {"id": TASK_SESSION, "limit": 20})),
                      [("user", "Please fix it"), ("assistant", "On it")], "cached task transcript")
                read_seconds = time.monotonic() - started
                steps = [line for line in diag.read_text().splitlines() if "Dot task read steps ms:" in line][len(old_steps):]
                measurements.append({"seconds": read_seconds, "steps": steps})
            record["cached_task_reads"] = {"reads": measurements, "burst_seconds": time.monotonic() - burst_started}
            immediate = rpc.call("sendMessage", {"id": session, "options": {"queue": True, "activeTurnOnly": False,
                "message": "Dot fixture after read", "inputId": "dot-smoke-after-read"}})
            check(immediate.get("ok") is True, f"room send after read was not confirmed: {immediate}")
            snapshot = fixture.call("snapshot")["dots"]
            exact(snapshot["taskSends"], [], "no send into any task after a read")
            exact(snapshot["sends"], [TEXT, "Dot fixture after read"], "the room alone received the message once")
            check(all(read["seconds"] < 4 for read in measurements),
                  f"cached task read waited for the list or close: {record['cached_task_reads']}")
            record["phase"] = "send into the task"
            sent = rpc.call("sendMessage", {"id": TASK_SESSION, "options": {"queue": True, "activeTurnOnly": False,
                                                                            "message": TASK_TEXT, "inputId": "dot-smoke-2"}})
            record["task_sent"] = sent
            check(sent.get("ok") is True and sent.get("sessionId") == TASK_SESSION, f"the send into the task was not confirmed: {sent}")
            record["phase"] = "send into the room after the task"
            # Another chat takes herder's writer tab; the room stays open in the tab that is let go.
            rpc.call("sendMessage", {"id": "chatgpt::" + setup["seedIds"][0], "options": {"queue": True, "activeTurnOnly": False,
                                                                                           "message": TEXT, "inputId": "dot-smoke-other"}})
            open_tabs = lambda: sorted(json.loads((case / "bezbrowser-audit.jsonl.state.json").read_text())["tabs"])
            before_send = open_tabs()
            again = rpc.call("sendMessage", {"id": session, "options": {"queue": True, "activeTurnOnly": False,
                                                                        "message": TEXT + " 2", "inputId": "dot-smoke-3"}})
            check(again.get("ok") is True, f"the room does not take a message after the task: {again}")
            # A tab already shows the room: a new one for every send filled the live profile (26.12).
            exact(open_tabs(), before_send, "tabs after a send into a room that a tab already shows")
            snapshot = fixture.call("snapshot")
            exact(snapshot["dots"]["taskSends"], [TASK_TEXT], "messages the task received")
            exact(snapshot["dots"]["sends"], [TEXT, "Dot fixture after read", TEXT + " 2"], "messages the room received")
            record["phase"] = "open a reply chain from a room post"
            # Herder may hold the room under its bare id (pro100, 29.12): the receipt names the parent as it was asked for.
            asked = session.removeprefix("chatgpt::")
            options = {"name":"Replies", "cwd":str(home), "parent":asked, "prompt":"Chain root", "requestKey":"start-chain"}
            child = rpc.call("createSession", {"options":options})
            exact(child.get("parentThreadId"), asked, "reply chain parent")
            chain = child["id"]
            expected = [("user", "Chain root"), ("assistant", "Dot heard: Chain root")]
            room = texts(rpc.call("getSessionMessages", {"id":session,"limit":20}))
            record["phase"] = f"unrendered root; child answer leaked: {expected[-1] in room}"
            for _ in range(5):  # the site may show a new chain only at a later look
                look = rpc.frame("getSessionMessages", {"id":chain,"limit":20})
                if look.get("result"):
                    break
                time.sleep(0.2)
            exact(texts(look.get("result") or []), expected, "isolated chain")
            check(expected[-1] not in room and expected[0] in room, "room must exclude child answers")
            check(("assistant", "Dot heard: " + TEXT + " 2") in room, "other chains stay in room")
            sent = rpc.call("sendMessage", {"id":chain,"options":{"queue":True,"activeTurnOnly":False,"message":"Follow up","inputId":"follow"}})
            check(sent.get("ok") is True, f"chain send: {sent}")
            exact(fixture.call("snapshot")["dots"]["editor"].strip(), DRAFT, "chain preserved room draft")
            rpc.close()
            rpc = start()
            stack.callback(rpc.close)
            rpc.call("initialize", {"harness":"chatgpt","ahapVersion":"0.1"})
            rpc.call("init")
            exact(rpc.call("getSession", {"id":chain})["parentThreadId"], session, "persisted parent")
            exact(rpc.call("createSession", {"options":options})["id"], chain, "idempotent restart")
            exact(texts(rpc.call("getSessionMessages", {"id":chain,"limit":20})), expected + [("user","Follow up"),("assistant","Dot heard: Follow up")], "chain after restart")
            exact(fixture.call("snapshot")["dots"]["sends"], snapshot["dots"]["sends"] + ["Chain root"], "only root in room composer")
            record["phase"] = "send a synthetic file into the Dot room"
            def attachment_send(name, caption, key):
                attachment = {"name": name, "mime_type": "text/plain", "data_base64": "aGVsbG8="}
                return rpc.call("sendMessage", {"id": session, "options": {"queue": True, "activeTurnOnly": False,
                    "message": caption, "inputId": key, "attachments": [attachment]}})
            delivered = attachment_send("fixture.txt", "Dot fixture attachment", "dot-smoke-file")
            check(delivered.get("ok") is True and delivered.get("nativeInputMessageId"), f"the Dot attachment was not confirmed: {delivered}")
            snapshot = fixture.call("snapshot")
            exact(snapshot["dots"]["sends"], [TEXT, "Dot fixture after read", TEXT + " 2", "Chain root", "Dot fixture attachment"], "one additional message")
            exact(snapshot["dots"]["sentFiles"][-1], [{"name": "fixture.txt", "ready": True, "text": "hello"}],
                  "the file arrived once, after its upload completed")
            exact(snapshot["dots"]["savedAttachmentCounts"][-1], 1, "one persisted attachment")
            history = rpc.call("getSessionMessages", {"id":session,"limit":20})
            stored = next(row for row in history if row.get("text") == "Dot fixture attachment")
            files = [part for part in stored["parts"] if part.get("type") in ("file","image")]
            exact([(part.get("name"),part.get("mime_type")) for part in files], [("fixture.txt","text/plain")], "saved file name and type in history")
            check("fixture-private-id" not in json.dumps(stored) and "private-file" not in json.dumps(stored) and "permission_set" not in json.dumps(stored), "no provider data leaked into history")
            record["phase"] = "persisted row absent on first receipt read"
            previous_reads = len(snapshot["dots"]["historyReads"])
            delayed = attachment_send("fixture.txt", "Dot fixture delayed history", "dot-smoke-delayed")
            check(delayed.get("ok") is True and delayed.get("nativeInputMessageId"), f"delayed persisted row must be found: {delayed}")
            snapshot = fixture.call("snapshot")
            exact(snapshot["dots"]["delayedHistoryReads"], 1, "one history read omitted the exact stored row")
            check(len(snapshot["dots"]["historyReads"]) >= previous_reads + 2, "receipt must perform another real history read")
            exact(snapshot["dots"]["sends"].count("Dot fixture delayed history"), 1, "never repeat the click")
            record["phase"] = "mixed text and image upload"
            attachment = {"name":"fixture.txt","mime_type":"text/plain","data_base64":"aGVsbG8="}
            mixed = rpc.call("sendMessage", {"id":session,"options":{"queue":True,"activeTurnOnly":False,
                "message":"Dot fixture mixed","inputId":"dot-smoke-mixed","attachments":[attachment,input_files(0)[0]]}})
            check(mixed.get("ok") is True and mixed.get("nativeInputMessageId"), f"mixed attachment delivery was not confirmed: {mixed}")
            snapshot = fixture.call("snapshot")
            exact([(f["name"], f["ready"]) for f in snapshot["dots"]["sentFiles"][-1]], [("fixture.txt",True),("inline.png",True)], "both chips are ready at the click")
            exact(snapshot["dots"]["savedAttachmentCounts"][-1], 2, "both attachments persisted")
            exact(snapshot["dots"]["sends"].count("Dot fixture mixed"), 1, "one click for the mixed batch")
            record["phase"] = "caption persisted but server did not retain file"
            partial = attachment_send("dropped.txt", "Dot fixture partial", "dot-smoke-partial")
            check(partial.get("ok") is True and partial.get("nativeInputMessageId") and partial.get("warning"),
                  f"must confirm the text while warning of lost attachment: {partial}")
            snapshot = fixture.call("snapshot")
            exact(snapshot["dots"]["savedAttachmentCounts"][-1], 0, "caption only persisted")
            exact(snapshot["dots"]["sends"].count("Dot fixture partial"), 1, "never send the caption twice")
            record["phase"] = "file without caption refuses before click"
            refused = attachment_send("fixture.txt", "", "dot-smoke-empty-caption")
            check(refused.get("notSubmitted") is True, f"file without text must be refused: {refused}")
            exact(fixture.call("snapshot")["dots"]["sends"], snapshot["dots"]["sends"], "no click for blank caption")
            record["phase"] = "upload never completes"
            failed = attachment_send("never-ready.txt", "Dot fixture pending", "dot-smoke-pending")
            check(failed.get("notSubmitted") is True, f"upload failure must refuse before click: {failed}")
            for _ in range(30):
                refused_snapshot = fixture.call("snapshot")["dots"]
                if refused_snapshot["attachmentCount"] == 0:
                    break
                time.sleep(0.1)
            exact(refused_snapshot["sends"], snapshot["dots"]["sends"], "no message on upload failure")
            exact(refused_snapshot["attachmentCount"], 0, "refused upload leaves the attachment slot empty")
            record["phase"] = "caption appeared but own chip remained"
            unknown = attachment_send("retained.txt", "Dot fixture unknown", "dot-smoke-retained")
            check(unknown.get("admissionUnknown") is True, f"uncleared chip means unknown, not confirmed: {unknown}")
            snapshot = fixture.call("snapshot")
            exact(snapshot["dots"]["sends"].count("Dot fixture unknown"), 1, "no retry after unclear click")
            record["phase"] = "a Dot's own question picker"
            first = fixture.call("dotAsk", {"question": "Fixture picker: which colour?", "options": ["Blue", "Green"]})
            second = fixture.call("dotAsk", {"question": "Fixture picker: ship today?", "options": [{"label": "Yes"}, {"label": "Later"}]})
            def pickers():
                rows = {row["id"]: row for row in rpc.call("getSessionMessages", {"id": session, "limit": 20})}
                return rows, rows.get(first, {}).get("question"), rows.get(second, {}).get("question")
            def settled(ready, seconds=30):
                # A room read reuses the page's own answer for 15 s (no own requests): a change shows on a later read.
                deadline = time.monotonic() + seconds
                while True:
                    got = pickers()
                    if ready(got) or time.monotonic() > deadline:
                        return got
                    time.sleep(1)
            _, one, two = pickers()
            exact(one, {"question": "Fixture picker: which colour?", "options": ["Blue", "Green"], "open": True}, "the first picker with its options")
            exact(two, {"question": "Fixture picker: ship today?", "options": ["Yes", "Later"], "open": True}, "the second picker with its options")
            pressed = fixture.call("dotPress", {"messageId": first, "index": 1})
            rows, one, two = settled(lambda got: got[1] is not None and got[1].get("open") is False)
            exact(one, {"question": "Fixture picker: which colour?", "options": ["Blue", "Green"], "open": False, "chosen": 1}, "the pressed picker is closed")
            exact(two and two["open"], True, "the other picker stays open")
            check(pressed not in rows, "the pressed option is no message of its own")
            record["phase"] = "a picker of unknown shape"
            odd = fixture.call("dotAskRaw", {"content": {"user_message": {"ask_question": {"prompt": "Fixture picker: odd shape?", "choices": [{"title": "One"}], "secret_note": "never shown"}}}})
            bare = fixture.call("dotAskRaw", {"content": {"ask_question": "Fixture picker: a bare string"}})
            rows, _, _ = settled(lambda got: odd in got[0] and bare in got[0])
            exact(rows.get(odd, {}).get("question"), {"question": "Fixture picker: odd shape?", "options": [], "open": True, "unknown": True,
                "unknown_fields": ["choices", "prompt", "secret_note"]}, "an unknown shape stays a read-only question with its text")
            exact(rows.get(odd, {}).get("text"), "Fixture picker: odd shape?", "its text is the Dot's message")
            exact((rows.get(bare, {}).get("question") or {}).get("unknown"), True, "a bare string is an unknown shape too")
            check("never shown" not in json.dumps(rows), "only field names leave the page, never other values")
            snapshot = fixture.call("snapshot")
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
    parser.add_argument("--locale", choices=["en","ru"], default="en")
    args = parser.parse_args()
    bins = {"herder-browser": (args.bin_dir / "herder-browser").resolve(strict=True)}
    record = run(bins, args.output.resolve(), args.locale)
    print(json.dumps({k: record[k] for k in ("status", "phase", "error", "steps", "fixture", "herder_stderr") if k in record}, ensure_ascii=False), flush=True)
    return 0 if record["status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
