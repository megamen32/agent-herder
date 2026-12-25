"""Loopback native API for the Rust owner's recovery and restart test."""
import hashlib
import json
import os
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit


session_id = os.environ.get("HERDER_FAKE_SESSION_ID", "ses_Interrupted")
base = "/api/session/" + session_id
started = int(time.time() * 1000) - 1000
session = {
    "id": session_id, "projectID": "project", "location": {"directory": str(Path.cwd())},
    "model": {"providerID": "fixture", "id": "main"},
    "time": {"created": started, "updated": started + 10, "busy": started},
}
inbox = []


def failed_recoveries(limit):
    """Newest-first history: a day of failed recovery attempts after work five hours ago."""
    error, rows, at = {"type": "provider.internal", "status": 503}, [], started + 10
    for attempt in range(30):
        key = f"opencode-recovery:{attempt:064x}:fallback"
        digest = hashlib.sha256(json.dumps(
            ["herder-opencode-synthetic-queue-v1", session_id, key], separators=(",", ":")).encode()).hexdigest()
        rows += [
            {"id": f"msg_Idle{attempt}", "type": "idle", "time": {"created": at}, "outcome": "failed", "error": error},
            {"id": f"msg_Fail{attempt}", "type": "assistant", "finish": "error", "error": error, "content": [],
             "model": session["model"], "time": {"created": at - 4, "completed": at - 2}},
            {"id": "msg_herderauto" + digest, "type": "synthetic", "text": "continue", "time": {"created": at - 6},
             "description": "Agent Herder completion",
             "metadata": {"agentHerderInputId": key, "agentHerderSessionId": session_id,
                          "agentHerderContinuation": "synthetic-queue-v1"}}]
        at -= 30000
    rows.append({"id": "msg_Human", "type": "user", "text": "work", "time": {"created": started - 5 * 3600000}})
    return rows[:limit]


def keeps_failing():
    """Newest-first history of a session whose every turn, ours included, fails at once with one error."""
    error, inputs = json.loads(Path("keeps-failing").read_text()), []
    human = {"type": "user", "text": "work"}
    inputs.append({**human, "id": "msg_Human", "time": {"created": started - 55 * 60000}})
    inputs += [{**row, **row["payload"], "time": {"created": started + 100 * n}} for n, row in enumerate(inbox, 1)]
    if Path("human-returned").exists():
        inputs.append({**human, "id": "msg_Return", "time": {"created": int(Path("human-returned").read_text())}})
    rows = []
    for n, row in enumerate(sorted(inputs, key=lambda row: row["time"]["created"])):
        at = row["time"]["created"]
        rows = [
            {"id": f"msg_Idle{n}", "type": "idle", "time": {"created": at + 30}, "outcome": "failed", "error": error},
            {"id": f"msg_Fail{n}", "type": "assistant", "finish": "error", "error": error, "content": [],
             "model": session["model"], "time": {"created": at + 10, "completed": at + 20}},
            row] + rows
    return rows


cursor = "next+/=&?"


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, body, status=200):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        path, query = urlsplit(self.path).path, parse_qs(urlsplit(self.path).query)
        if path == "/openapi.json":
            paths = {"/api/session": {"get": {}, "post": {}}, "/api/event": {"get": {}}}
            if not Path("no-synthetic").exists():
                paths["/api/session/{sessionID}/synthetic"] = {"post": {}}
            return self.reply({"openapi": "3.1.0", "paths": paths})
        if path == "/api/session":
            assert query["limit"] == ["32"]
            if "cursor" not in query:
                assert query["order"] == ["desc"] and query["archived"] == ["false"]
                return self.reply({"data": [], "cursor": {"next": cursor}})
            assert query["cursor"] == [cursor]
            listed = [session]
            if Path("keeps-failing").exists():
                # The owner visits sessions one by one, newest first: reaching this one ends its scan.
                listed.append({**session, "id": "ses_ScanEnd", "time": {**session["time"], "updated": started}})
            return self.reply({"data": listed, "cursor": {"next": None}})
        if path == "/api/session/active":
            return self.reply({"data": {}})
        if path == "/api/session/ses_Offline":
            return self.reply({"code": "service_starting"}, 503)
        if path == "/api/session/ses_ScanEnd":
            Path("scan-finished").touch()
            return self.reply({"_tag": "SessionNotFoundError", "sessionID": "ses_ScanEnd"}, 404)
        if path in ("/api/session/ses_Missing", "/api/session/ses_WrongMiss"):
            return self.reply({"_tag": "SessionNotFoundError", "sessionID": "ses_Missing"}, 404)
        if path == base and Path("recovery-loop").exists():
            clocks = {"created": started - 6 * 3600000, "updated": started + 10, "busy": started, "idle": started + 10}
            return self.reply({"data": {**session, "outcome": "failed", "time": clocks}})
        if path == base and Path("keeps-failing").exists():
            rows = keeps_failing()
            clocks = {"created": started - 60 * 60000, "updated": rows[0]["time"]["created"],
                      "busy": rows[2]["time"]["created"], "idle": rows[0]["time"]["created"]}
            return self.reply({"data": {**session, "outcome": "failed", "time": clocks}})
        if path == base:
            if inbox and Path("restarted").exists():
                Path("rechecked").touch()
            return self.reply({"data": session})
        if path in (base + "/form", base + "/permission"):
            return self.reply({"data": []})
        if path == base + "/inbox":
            return self.reply({"data": [] if Path("keeps-failing").exists() else inbox})
        if path == base + "/message" and Path("keeps-failing").exists():
            return self.reply({"data": keeps_failing()[:int(query["limit"][0])]})
        if path == base + "/message" and Path("recovery-loop").exists():
            Path("history-read").touch()
            return self.reply({"data": failed_recoveries(int(query["limit"][0]))})
        if path == base + "/message":
            if Path("assistant-only").exists() and query.get("type") == ["user"]:
                return self.reply({"code": "user_message_unavailable"}, 503)
            if Path("partial-message-history").exists():
                return self.reply({"data": [{"type": "user", "id": "partial-user", "text": "work", "time": {"created": started}},
                                             {"type": "assistant", "id": "partial-answer", "time": {"created": started + 1}}]})
            if Path("foreign-message-history").exists():
                return self.reply({"data": [{"type": "user", "id": "foreign", "sessionID": "ses_Other",
                                             "text": "not this session", "time": {"created": started}}]})
            if Path("assistant-history").exists() and query.get("type") == ["assistant"]:
                return self.reply({"data": [{"type": "user", "id": "msg_Noise", "text": "not an answer", "time": {"created": started + 21}},
                                            {"type": "assistant", "id": "msg_Answer",
                                             "content": [{"type": "text", "text": "fixture answer"}],
                                             "time": {"created": started + 20}}]})
            if Path("large-stream-history").exists():
                index = int(query.get("cursor", ["0"])[0])
                return self.reply({"data": [{"type": "user", "id": f"stream-{index}",
                                             "text": "x" * (1024 * 1024),
                                             "time": {"created": started + index}}],
                                   "cursor": {"next": str(index + 1) if index < 19 else None}})
            if Path("oversized-history").exists():
                return self.reply({"data": [{"type": "user", "id": "oversized", "text": "x" * (16 * 1024 * 1024 + 1),
                                             "time": {"created": started}}], "cursor": {"next": "changed" if Path("history-changed").exists() else None}})
            if Path("oversized-paged-history").exists():
                second = query.get("cursor") == ["huge-page-2"]
                return self.reply({"data": [{"type": "user", "id": "huge-2" if second else "huge-1",
                                             "text": "x" * (16 * 1024 * 1024 + 1) if second else "first",
                                             "time": {"created": started}}],
                                   "cursor": {"next": None if second else "huge-page-2"}})
            if Path("long-turn-history").exists():
                # Newest first: one turn whose steps fill the first page, its prompt is on the second.
                rows = [{"type": "assistant", "id": f"msg_Step{i}", "content": [{"type": "text", "text": f"step {i}"}],
                         "finish": "stop" if i == 60 else "tool-calls",
                         "time": {"created": started + i, "completed": started + i}} for i in range(60, 0, -1)]
                rows.append({"type": "user", "id": "msg_Prompt", "text": "long work", "time": {"created": started}})
                second = query.get("cursor") == ["long-turn-2"]
                return self.reply({"data": rows[50:] if second else rows[:50],
                                   "cursor": {"next": None if second else "long-turn-2"}})
            if Path("large-history").exists():
                offset = 100 if query.get("cursor") == ["history-page-2"] else 0
                suffix = "changed" if Path("history-changed").exists() else "stable"
                rows = [{"type": "user", "id": f"msg_{i}", "text": f"{suffix}-{i}",
                         "time": {"created": started + i}} for i in range(offset, min(offset + 100, 101))]
                return self.reply({"data": rows, "cursor": {"next": "history-page-2" if offset == 0 else None, "previous": None}})
            return self.reply({"data": [{"type": "user", "id": "msg_Input",
                                         "text": "fixture work", "time": {"created": started + 10}}]})
        if path.startswith(base + "/message/"):
            for row in inbox:
                key = row["payload"]["metadata"]["agentHerderInputId"]
                if path == base + "/message/" + row["id"] and (key.startswith("compat-resume:v1:") or Path("confirm-waits").exists()
                                                                     or Path("keeps-failing").exists()):
                    return self.reply({"data": {**row, **row["payload"]}})
            return self.reply({"_tag": "MessageNotFoundError", "sessionID": session_id,
                               "messageID": path.split("/")[-1]}, 404)
        self.reply({}, 404)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == base + "/prompt":
            with open("wake-submissions", "a") as out:
                print(session_id, "prompt", file=out)
            return self.reply({"data": {"id": "msg_Queued", "sessionID": session_id,
                                        "delivery": body["delivery"]}})
        assert self.path == base + "/synthetic"
        if Path("no-synthetic").exists() or Path("no-synthetic-post").exists():
            return self.reply({"code": "route_not_found"}, 404)
        assert body["resume"] and body["delivery"] == "queue"
        row = {"id": body["id"], "sessionID": session_id, "time": {"created": started + 30},
               "type": "synthetic", "delivery": "queue",
               "payload": {k: body[k] for k in ("text", "description", "metadata")}}
        inbox.append(row)
        with open("native-sends", "a") as out:
            print(body["metadata"]["agentHerderInputId"], file=out)
        if body["metadata"]["agentHerderInputId"].startswith("wait-wake:"):
            with open("wake-submissions", "a") as out:
                print(session_id, "synthetic-queue", file=out)
        self.reply({"data": row})


with HTTPServer(("127.0.0.1", 0), Handler) as server:
    print(server.server_port, flush=True)
    server.serve_forever()
