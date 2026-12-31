#!/usr/bin/env python3
"""Docs check: reproduce the post-answer race at the OpenCode v2 HTTP boundary."""

import argparse
import json
import os
from pathlib import Path
import socket
import threading

from codex_recovery_stand import http_fixture, model_fixture, namespace, require, wait_for
from opencode_mcp_create_stand import api
from opencode_recovery_stand import call, opencode, provider

PROMPT = "Run the fixture background command and return the hand-out answer."
ANSWER = json.dumps({"outcome": "waits", "checked": "nothing", "result": "Fixture: CI is pending."})
COMMAND = 'while [ ! -e release-shell ]; do sleep 0.1; done; printf fixture-shell-ended'


def provider_handler(background_wake):
    fixture = model_fixture()

    class Worker(fixture.Handler):
        def chat(self, request, sequence):
            for message in request.get("messages", []):
                if message.get("role") != "user":
                    continue
                text = json.dumps(message.get("content", ""))
                notice = text.split("<background-result ", 1)
                if len(notice) == 2 and "fixture-shell-ended" in notice[1]:
                    background_wake.set()
            delta = {"role": "assistant", "content": ANSWER}
            finish = "stop"
            if sequence == 1:
                if "shell" not in fixture.tool_names(request):
                    return self.reply(400, "text/plain", b"fixture requires the direct shell tool")
                arguments = {"command": COMMAND, "description": "Fixture command", "background": True}
                delta = {"role": "assistant", "tool_calls": [{
                    "index": 0, "id": "call_fixture_shell", "type": "function",
                    "function": {"name": "shell", "arguments": json.dumps(arguments)},
                }]}
                finish = "tool_calls"
            chunks = [
                {"choices": [{"index": 0, "delta": delta, "finish_reason": None}]},
                {"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]},
            ]
            body = "".join(
                "data: " + json.dumps(dict(chunk, id=f"fixture-{sequence}",
                                           object="chat.completion.chunk", created=0, model="herder-test")) + "\n\n"
                for chunk in chunks
            ) + "data: [DONE]\n\n"
            return self.reply(200, "text/event-stream", body.encode())

    return Worker


def probe(endpoint, project, background_wake):
    session = call(endpoint, "/api/session", {"title": "hand-out · isolated worker end probe"})["id"]
    path = f"/api/session/{session}"
    call(endpoint, path + "/prompt", {"text": PROMPT})

    def final_answer():
        messages = call(endpoint, path + "/message?limit=20")
        return next((row for row in messages
                     if row.get("type") == "assistant" and row.get("finish") == "stop"
                     and any(part.get("type") == "text" and part.get("text") == ANSWER
                             for part in row.get("content", []))), None)

    wait_for("the native assistant did not finish its waits answer", final_answer, seconds=30)
    jobs = call(endpoint, f"/api/experimental/job?sessionID={session}&kind=shell")
    running = [job for job in jobs if job.get("status") == "running"]
    require(len(running) == 1, "the terminal answer did not have one live shell")
    require(not background_wake.is_set(), "a shell result was seen before the fixture released it")
    print("Native waits answer is terminal; 1 background shell is still running.", flush=True)

    # Reproduce the race between the coordinator snapshot and the cancellation
    # write. Do not send another user input. The fake provider is the observer:
    # seeing the shell result there proves the native inbox already admitted it.
    (project / "release-shell").touch()
    woke = background_wake.wait(8)
    status, _ = api(endpoint, f"/api/experimental/job/{running[0]['id']}/cancel?quiet=true", {})
    print(f"Quiet cancel HTTP {status}; model turns started by the shell result: {int(woke)}.", flush=True)
    require(status == 204, "the native quiet-cancel attempt did not return 204")
    require(not woke, "a completed shell started another model turn after the waits answer")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--opencode", type=Path, required=True)
    args = parser.parse_args()
    require(os.environ.get("HERDER_FIXTURE_PARENT_NET") not in (None, namespace())
            and {name for _, name in socket.if_nameindex()} == {"lo"},
            "run this docs check with tests/native/launch.py")
    os.umask(0o077)
    project = Path("/herder-owner-home") / "project"
    project.mkdir()
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        endpoint = f"http://127.0.0.1:{listener.getsockname()[1]}"
    wake = threading.Event()
    with http_fixture(provider_handler(wake)) as url:
        (project / "opencode.json").write_text(json.dumps({
            "autoupdate": False, "model": "fixture/herder-test",
            "provider": {"fixture": provider(url, "fixture-only", ["herder-test"])},
            "permissions": [{"action": "shell", "resource": "*", "effect": "allow"}],
        }))
        env = dict(os.environ, OPENCODE_SERVER_PASSWORD="fixture-only",
                   OPENCODE_DISABLE_AUTOUPDATE="1", OPENCODE_DISABLE_MODELS_FETCH="1")
        with opencode(args.opencode, project, endpoint, env, project / "server.log"):
            probe(endpoint, project, wake)


if __name__ == "__main__":
    main()
