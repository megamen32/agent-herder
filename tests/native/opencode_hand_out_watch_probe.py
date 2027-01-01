#!/usr/bin/env python3
"""Exercise the actual OpenCode before-tool boundary with a fake CI command and model."""

import argparse
import json
import os
from pathlib import Path
import shutil
import socket
import threading

from codex_recovery_stand import http_fixture, model_fixture, namespace, require, wait_for
from opencode_recovery_stand import call, opencode, provider

PROMPT = 'fixture: you do this one item of the shared list "fixture".'
ANSWER = json.dumps({"outcome": "waits", "checked": "nothing", "result": "CI is pending."})
FEEDBACK = "Herder follows the GitHub checks. Finish with waits."


def provider_handler(wake, feedback):
    fixture = model_fixture()

    class Worker(fixture.Handler):
        def chat(self, request, sequence):
            messages = json.dumps(request.get("messages", []))
            if "<background-result " in messages and "fixture-watch-ended" in messages:
                wake.set()
            if FEEDBACK in messages:
                feedback.set()
            delta = {"role": "assistant", "content": ANSWER}
            finish = "stop"
            if sequence == 1:
                require("shell" in fixture.tool_names(request), "fixture requires the direct shell tool")
                args = {"command": "gh run watch 123 --interval 20", "background": True}
                delta = {"role": "assistant", "tool_calls": [{
                    "index": 0, "id": "call_ci_watch", "type": "function",
                    "function": {"name": "shell", "arguments": json.dumps(args)},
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


def probe(endpoint, project, wake, feedback):
    session = call(endpoint, "/api/session", {"title": "hand-out · fixture"})["id"]
    path = f"/api/session/{session}"
    call(endpoint, path + "/prompt",
         {"text": PROMPT, "metadata": {"agentHerderInputId": "job-" + "a" * 64 + ":1:agent.ask:g0"}})

    def answered():
        return any(row.get("type") == "assistant" and row.get("finish") == "stop"
                   and any(part.get("text") == ANSWER for part in row.get("content", []))
                   for row in call(endpoint, path + "/message?limit=20"))

    wait_for("the native assistant did not finish its waits answer", answered, seconds=30)
    jobs = call(endpoint, f"/api/experimental/job?sessionID={session}&kind=shell")
    (project / "release-watch").touch()
    if jobs:
        # Red path: see the shell completion cross the model-request boundary.
        wake.wait(8)
    print(f"waits received; native shell jobs: {len(jobs)}; "
          f"watcher started: {int((project / 'watch-started').exists())}; "
          f"post-answer model requests from watcher: {int(wake.is_set())}; "
          f"Herder feedback seen: {int(feedback.is_set())}.", flush=True)
    require(not jobs and not (project / "watch-started").exists() and not wake.is_set(),
            "a GitHub checks watcher ran in the hand-out session")
    require(feedback.is_set(), "the model did not receive Herder's reason before answering waits")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--opencode", type=Path, required=True)
    parser.add_argument("--plugin", type=Path, required=True)
    parser.add_argument("--hook-binary", type=Path, required=True)
    args = parser.parse_args()
    require(os.environ.get("HERDER_FIXTURE_PARENT_NET") not in (None, namespace())
            and {name for _, name in socket.if_nameindex()} == {"lo"},
            "run this docs check with tests/native/launch.py")
    os.umask(0o077)
    project = Path("/herder-owner-home") / "project"
    project.mkdir()
    plugins = Path(os.environ["XDG_CONFIG_HOME"]) / "opencode" / "plugins"
    plugins.mkdir(parents=True)
    shutil.copyfile(args.plugin, plugins / "agent-herder-keys.js")
    gh = project / "gh"
    gh.write_text("#!/bin/sh\ntouch watch-started\n"
                  "while [ ! -e release-watch ]; do sleep 0.1; done\necho fixture-watch-ended\n")
    gh.chmod(0o700)
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        endpoint = f"http://127.0.0.1:{listener.getsockname()[1]}"
    wake, feedback = threading.Event(), threading.Event()
    with http_fixture(provider_handler(wake, feedback)) as url:
        (project / "opencode.json").write_text(json.dumps({
            "autoupdate": False, "model": "fixture/herder-test",
            "provider": {"fixture": provider(url, "fixture-only", ["herder-test"])},
            "permissions": [{"action": "shell", "resource": "*", "effect": "allow"}],
        }))
        env = dict(os.environ, OPENCODE_SERVER_PASSWORD="fixture-only",
                   OPENCODE_DISABLE_AUTOUPDATE="1", OPENCODE_DISABLE_MODELS_FETCH="1",
                   AGENT_HERDER_HOOK_BINARY=str(args.hook_binary),
                   PATH=f"{project}:{os.defpath}")
        with opencode(args.opencode, project, endpoint, env, project / "server.log"):
            probe(endpoint, project, wake, feedback)


if __name__ == "__main__":
    main()
