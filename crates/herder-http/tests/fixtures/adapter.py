"""Synthetic AHAP peer. Only this process supplies fixture sessions and replies."""
import json
import os
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

journal = Path(os.environ["HOME"]) / "messages.json"
messages = json.loads(journal.read_text()) if journal.exists() else []
session = {"id": "http-session", "harness": "chatgpt", "title": "HTTP fixture session",
           "status": "idle", "meta": {"nativeStateObserved": True}, "cwd": os.getcwd(), "lastActivity": datetime.now(timezone.utc).isoformat()}
sessions = [session]
for line in sys.stdin:
    request = json.loads(line)
    method, params = request["method"], request.get("params", {})
    if method == "initialize":
        result = {"harness": "chatgpt", "capabilities": {"methods": [
            "init", "listSessions", "getSession", "createSession", "getSessionMessages", "sendMessage"],
            "deliveryModes": ["queue"]}}
    elif method == "init":
        result = None
    elif method == "createSession":
        if len(sessions) > 0 and messages:
            session = {**sessions[0], "id": f"http-session-{len(sessions) + 1}",
                       "title": f"HTTP fixture session {len(sessions) + 1}",
                       "lastActivity": (datetime.now(timezone.utc) - timedelta(days=2)).isoformat()}
            sessions.append(session)
        result = session
    elif method == "getSession":
        result = next((item for item in sessions if item["id"] == params["id"]), None)
    elif method == "listSessions":
        result = sessions
    elif method == "getSessionMessages":
        result = messages
    elif method == "sendMessage":
        options = params["options"]
        target = next(item for item in sessions if item["id"] == params["id"])
        mid = f"input-{len(messages)}"
        for role, text in [("user", options["message"]), ("assistant", "Fixture reply to " + options["message"])]:
            messages.append({"id": f"{role}-{mid}", "role": role, "text": text, "timestamp": target["lastActivity"]})
        messages[-2]["id"] = mid
        journal.write_text(json.dumps(messages))
        result = {"ok": True, "admitted": True, "inputId": options["inputId"], "nativeInputMessageId": mid,
                  "sessionId": target["id"], "harness": target["harness"]}
    else:
        raise ValueError("unexpected fixture method")
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
