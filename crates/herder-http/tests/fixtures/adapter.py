"""Synthetic AHAP peer. Only this process supplies fixture sessions and replies."""
import json
import os
import sys
from datetime import datetime, timezone
from pathlib import Path

journal = Path(os.environ["HOME"]) / "messages.json"
messages = json.loads(journal.read_text()) if journal.exists() else []
session = {"id": "http-session", "harness": "chatgpt", "title": "HTTP fixture session",
           "status": "idle", "meta": {"nativeStateObserved": True}, "cwd": os.getcwd(), "lastActivity": datetime.now(timezone.utc).isoformat()}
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
        mid = f"input-{len(messages)}"
        for role, text in [("user", options["message"]), ("assistant", "Fixture reply to " + options["message"])]:
            messages.append({"id": f"{role}-{mid}", "role": role, "text": text, "timestamp": session["lastActivity"]})
        messages[-2]["id"] = mid
        journal.write_text(json.dumps(messages))
        result = {"ok": True, "admitted": True, "inputId": options["inputId"], "nativeInputMessageId": mid,
                  "sessionId": session["id"], "harness": session["harness"]}
    else:
        raise ValueError("unexpected fixture method")
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
