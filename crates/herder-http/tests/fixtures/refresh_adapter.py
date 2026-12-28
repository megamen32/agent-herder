"""Synthetic AHAP peer for the adapter refresh test. The version is the file name (runner-<v>.py)."""
import json
import os
import sys
import time
from pathlib import Path

VERSION = Path(__file__).stem.removeprefix("runner-")
home = Path(os.environ["HOME"])
instance = os.environ["AHAP_BROWSER_PAGE_ID"]
(home / "pids").mkdir(exist_ok=True)
(home / "pids" / instance).write_text(str(os.getpid()))
journal = home / f"messages-{instance}.json"
messages = json.loads(journal.read_text()) if journal.exists() else []
session = {"id": "http-session", "harness": "chatgpt", "title": f"runner {VERSION} {instance}",
           "status": "idle", "meta": {"nativeStateObserved": True}, "cwd": os.getcwd(),
           "lastActivity": "2026-11-29T10:00:00Z"}
for line in sys.stdin:
    request = json.loads(line)
    method, params = request["method"], request.get("params", {})
    if method == "initialize":
        result = {"harness": "chatgpt", "capabilities": {"methods": [
            "init", "listSessions", "getSession", "createSession", "getSessionMessages", "sendMessage"],
            "deliveryModes": ["queue"]}}
    elif method == "init":
        result = None
    elif method in ("createSession", "getSession"):
        result = session
    elif method == "listSessions":
        result = [session]
    elif method == "getSessionMessages":
        result = messages
    elif method == "sendMessage":
        options = params["options"]
        with (home / "trace.log").open("a") as trace:
            trace.write(f"{VERSION} {instance} send {options['message']}\n")
        if "slow" in options["message"]:
            time.sleep(4)
        mid = f"input-{len(messages)}"
        for role, text in [("user", options["message"]), ("assistant", "Reply from " + VERSION + ": " + options["message"])]:
            messages.append({"id": f"{role}-{mid}", "role": role, "text": text, "timestamp": session["lastActivity"]})
        messages[-2]["id"] = mid
        journal.write_text(json.dumps(messages))
        result = {"ok": True, "admitted": True, "inputId": options["inputId"], "nativeInputMessageId": mid,
                  "sessionId": session["id"], "harness": session["harness"]}
    else:
        raise ValueError("unexpected fixture method")
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
