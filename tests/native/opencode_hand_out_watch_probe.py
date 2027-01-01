#!/usr/bin/env python3
"""Probe OpenCode watcher admission and the lifetime of an already-started shell."""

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


def provider_handler(wake, feedback, command, running_marker=None):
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
                args = {"command": command, "background": True}
                delta = {"role": "assistant", "tool_calls": [{
                    "index": 0, "id": "call_ci_watch", "type": "function",
                    "function": {"name": "shell", "arguments": json.dumps(args)},
                }]}
                finish = "tool_calls"
            elif sequence == 2 and running_marker is not None:
                wait_for("the background command did not start before the answer",
                         running_marker.exists, seconds=10)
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


def probe(endpoint, project, wake, feedback, already_running):
    session = call(endpoint, "/api/session", {"title": "hand-out · fixture"})["id"]
    path = f"/api/session/{session}"
    call(endpoint, path + "/prompt",
         {"text": PROMPT, "metadata": {"agentHerderInputId": "job-" + "a" * 64 + ":1:agent.ask:g0"}})

    def answered():
        rows = call(endpoint, path + "/message?limit=20")
        has_answer = any(row.get("type") == "assistant" and row.get("finish") == "stop"
                         and any(part.get("text") == ANSWER for part in row.get("content", []))
                         for row in rows)
        return has_answer and (not already_running or any(row.get("type") == "idle" for row in rows))

    wait_for("the native assistant did not finish its waits answer", answered, seconds=30)
    jobs = call(endpoint, f"/api/experimental/job?sessionID={session}&kind=shell")
    if already_running:
        # Capture state before letting the command exit. A later exit is not cleanup.
        pid = int((project / "watch-started").read_text())
        try:
            os.kill(pid, 0)  # Check the disposable fixture process without signalling it.
            alive = True
        except ProcessLookupError:
            alive = False
        running = sum(job.get("status") == "running" for job in jobs)
        (project / "release-watch").touch()
        wake.wait(8)
        print(f"waits received; native shell jobs still running: {running}; "
              f"fixture process alive: {int(alive)}; "
              f"post-answer model requests from shell: {int(wake.is_set())}.", flush=True)
        require(not running and not alive and not wake.is_set(),
                "an already-running shell survived the final answer or woke the session")
        return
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
    parser.add_argument("--already-running", action="store_true",
                        help="red acceptance probe for a shell outside the watcher admission rule")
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
    executable = project / ("fixture-background" if args.already_running else "gh")
    command = "./fixture-background" if args.already_running else "gh run watch 123 --interval 20"
    executable.write_text("#!/bin/sh\necho \"$$\" > watch-pid\nmv watch-pid watch-started\n"
                          "while [ ! -e release-watch ]; do sleep 0.1; done\necho fixture-watch-ended\n")
    executable.chmod(0o700)
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        endpoint = f"http://127.0.0.1:{listener.getsockname()[1]}"
    wake, feedback = threading.Event(), threading.Event()
    running_marker = project / "watch-started" if args.already_running else None
    with http_fixture(provider_handler(wake, feedback, command, running_marker)) as url:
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
            probe(endpoint, project, wake, feedback, args.already_running)


if __name__ == "__main__":
    main()
