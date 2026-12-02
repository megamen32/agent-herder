"""Replay a native capacity failure and observe recovery from the Claude Web CLI delivery boundary."""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shutil
import socket
import sqlite3
import sys

import codex_recovery_stand as stand
from v1_codex_stand import fixture_config


CHILD = "CAPACITY_FIXTURE_CHILD"


def exercise(parent_ns):
    assert stand.namespace() != parent_ns and {n for _, n in socket.if_nameindex()} == {"lo"}
    root = Path("/stand")
    assert root.is_mount()
    os.umask(0o077)
    root.chmod(0o700)
    codex = root / "codex"
    shutil.copyfile("/fixture/codex", codex)
    codex.chmod(0o500)
    owner = Path("/fixture/owner")
    home, cwd, sock = root / "home", root / "project", root / "sock"
    home.mkdir()
    cwd.mkdir()
    env = {"HOME": str(home), "CODEX_HOME": str(home), "PATH": "/usr/bin:/bin"}
    data = stand.make_owner_profile(root, codex, home, cwd, sock)
    profile = root / "profile.json"
    stand.private_write(profile, json.dumps(data))
    stand.private_write(root / "session-autostart.json", json.dumps({
        "version": 8, "enabled": True, "sessions": [], "recoverOnFailure": True}))
    module = stand.model_fixture()

    class Provider(module.Handler):
        injected = False

        def send_responses(self, request, sequence):
            if CHILD in json.dumps(request.get("input")) and not Provider.injected:
                Provider.injected = True
                event = {"type": "response.failed", "response": {"id": "resp_failure",
                         "status": "failed", "error": {"code": "server_is_overloaded",
                         "message": "Selected model is at capacity. Please try a different model."}}}
                body = f"event: response.failed\ndata: {json.dumps(event)}\n\n"
                return self.reply(200, "text/event-stream", body.encode())
            return super().send_responses(request, sequence)

    with ExitStack() as stack:
        url = stack.enter_context(stand.http_fixture(Provider))
        stand.private_write(home / "config.toml", fixture_config(url) +
                            "request_max_retries = 0\nstream_max_retries = 0\n")
        stack.enter_context(stand.codex_server(codex, sock, env, cwd))
        read, wait = stack.enter_context(stand.native_client(sock, home))
        def seed(prompt):
            sid = read("thread/start", {"cwd": str(cwd)})["thread"]["id"]
            turn = read("turn/start", {"threadId": sid, "turnTrigger": "composer",
                        "input": [{"type": "text", "text": prompt}]})["turn"]["id"]
            return sid, wait(sid, turn)

        parent = "session_capacityfixture"
        inbox = root / "inbox.jsonl"
        inbox.touch()
        cli = root / "fixture-claude"
        stand.private_write(cli, """#!/usr/bin/python3
import json
import sys
from pathlib import Path
flags = sys.argv[1:-1]
assert flags == ["-p", "--cloud", "session_capacityfixture", "--output-format", "json"], flags
with Path("/stand/inbox.jsonl").open("a") as out:
    print(json.dumps(sys.argv[-1]), file=out)
print(json.dumps({"ok": True, "session_id": flags[2]}))
""")
        cli.chmod(0o700)
        env["HERDER_CLAUDE_WEB_CLI"] = str(cli)
        child, failed = seed(CHILD)
        with stand.owner_client(owner, profile, env) as provision:
            def register():
                result = provision.request("tools/call", {"_meta": stand.MCP_META, "name": "session",
                    "arguments": dict(action="register", instance_ref=stand.INSTANCE,
                                      native_session_id=child, request_key=f"register-{child}")})
                value = result["structuredContent"]
                if value.get("code") == "authority_busy" and value.get("effect") == "none":
                    return None
                assert not result.get("isError"), value
                return value["session_ref"]
            ref = stand.wait_for("session registration", register)
        # Replay the stored parent attribution of an already-created child.
        with sqlite3.connect(data["database"]) as db:
            db.create_function("herder_writer_version", 0, lambda: 3)
            peer = dict(hostId="claude-web", harness="claude", nativeSessionId=parent)
            db.execute("INSERT OR REPLACE INTO settings VALUES "
                       "(json_array('attribution',?), 'created_by', ?, 1, CURRENT_TIMESTAMP)",
                       (ref, json.dumps(dict(created_by_session=peer))))
        activation = root / "recovery-enabled.json"
        stand.private_write(activation, "true")
        files = {"human_stops": ("stops", "sessions"), "human_requests": ("questions", "requests"),
                 "choices": ("choices", "requests"), "unfinished_sessions": ("unfinished", "sessions")}
        handoff = {"native_sessions": [child], "activation_file": str(activation)}
        for key, (name, field) in files.items():
            path = root / (name + ".json")
            stand.private_write(path, json.dumps({"version": 1, field: []}))
            handoff[key] = str(path)
        data["owner"]["codex_recovery"] = {"autopilot_state_dir": str(root), "legacy_handoff": handoff}
        stand.private_write(profile, json.dumps(data))
        stack.enter_context(stand.owner_client(owner, profile, env))
        print(json.dumps({"child": child, "failed_turn": failed["id"], "error": failed["error"]}), flush=True)
        assert failed["status"] == "failed" and failed["error"]["codexErrorInfo"] == "serverOverloaded", failed

        def messages():
            return [json.loads(line) for line in inbox.read_text().splitlines()]

        try:
            stand.wait_for("three parent messages", lambda: len(messages()) >= 3, seconds=100)
        finally:
            print(json.dumps({"parent": parent, "messages": messages(),
                              "child_turns": [(t["id"], t["status"]) for t in stand.turns(read, child)]}),
                  flush=True)
        failure, retry, success = messages()
        assert all(child in message for message in (failure, retry, success))
        assert "outcome=failed" in failure and "outcome=retrying" in retry
        assert "outcome=completed" in success and module.ANSWER in success
        first, recovered = stand.turns(read, child)
        assert first["id"] == failed["id"] and recovered["status"] == "completed"
        assert any(row[0] == child and row[1] == "confirmed" and
                   json.loads(row[2])["native_id"] == recovered["id"]
                   for row in stand.receipt_rows(Path(data["database"])))
        print(json.dumps({"result": "PASS", "owner_sha256": stand.digest(owner),
                          "codex_sha256": stand.digest(codex)}))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--inside"]:
        exercise(sys.argv[2])
    else:
        stand.main(__file__, __doc__)
