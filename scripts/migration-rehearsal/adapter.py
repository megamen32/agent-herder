"""Local AHAP fixture. The native effect counter intentionally has no deduplication."""
import json
import sys
from pathlib import Path

root = Path.home()
catalog = root / "native.json"
effects = root / "effects.json"
for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    params = request.get("params", {})
    ids = json.loads(catalog.read_text())
    if method == "initialize":
        value = {"harness": "chatgpt", "capabilities": {"methods": [
            "init", "getSession", "listSessions", "getSessionMessages", "sendMessage",
            "createSession", "stopSession"], "deliveryModes": ["queue"]}}
    elif method == "init":
        value = None
    elif method == "createSession":
        ids.append("new-session")
        catalog.write_text(json.dumps(ids))
        value = {"id": "new-session", "harness": "chatgpt"}
    elif method in ("listSessions", "getSession"):
        rows = [{"id": i, "harness": "chatgpt", "status": "idle", "cwd": str(root)} for i in ids]
        value = rows if method == "listSessions" else next((r for r in rows if r["id"] == params["id"]), None)
    elif method == "sendMessage":
        rows = json.loads(effects.read_text())
        key = params["options"]["inputId"]
        mid = "msg-" + str(len(rows))
        rows.append({"id": mid, "session": params["id"], "role": "user", "text": params["options"]["message"]})
        effects.write_text(json.dumps(rows))
        value = {"ok": True, "admitted": True, "inputId": key, "nativeInputMessageId": mid}
    elif method == "getSessionMessages":
        value = [r for r in json.loads(effects.read_text()) if r["session"] == params["id"]]
    elif method == "stopSession":
        value = {"ok": True}
    else:
        raise ValueError("unsupported fixture operation")
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": value}), flush=True)
