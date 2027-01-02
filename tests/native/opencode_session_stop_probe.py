#!/usr/bin/env python3
"""Live docs check: four ways to end a background shell in real OpenCode."""

import argparse
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import re
import select
import signal
import socket
import subprocess
import threading
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from codex_recovery_stand import MCP_META, http_fixture, make_authority, namespace, require, wait_for
from opencode_hand_out_watch_probe import ANSWER, provider_handler
from opencode_recovery_stand import call, messages, opencode, provider

CASES = ("natural", "archive", "stop", "external")
INSTANCE = "sleep-fixture"
PASSWORD = "fixture-only"
MODEL = "herder-test"


@contextmanager
def herder(binary, root, schema, project, native):
    gate, database = make_authority(root, schema)
    profile = root / "profile.json"
    profile.write_text(json.dumps({
        "database": str(database), "gate": str(gate), "generation": "fixture",
        "owner": {
            "kind": "opencode", "node": INSTANCE, "instance": INSTANCE, "principal": "fixture-owner",
            "executable": "/usr/bin/true", "code_home": str(root), "cwd": str(project),
            "ahap_base_url": native, "ahap_env": {"AHAP_OPENCODE_PASSWORD": PASSWORD},
        },
    }))
    log = root / "herder.log"
    with log.open("wb") as out, subprocess.Popen([
        binary, "--trusted-owner-profile", profile, "--listen", "127.0.0.1:0",
    ], stdout=out, stderr=out) as child:
        try:
            def address():
                if child.poll() is not None:
                    raise RuntimeError(f"isolated Herder exited: {log.read_text()[-4000:]}")
                return re.search(r"herder-http: listening on (127\.0\.0\.1:[0-9]+)", log.read_text())

            ready = wait_for("isolated Herder did not listen", address, seconds=30)
            yield "http://" + ready[1]
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=5)


def tool(endpoint, name, **arguments):
    data = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "_meta": MCP_META, "arguments": arguments}}
    request = Request(endpoint + "/mcp", data=json.dumps(data).encode(), headers={
        "Content-Type": "application/json", "Accept": "application/json, text/event-stream",
        "Mcp-Protocol-Version": MCP_META["io.modelcontextprotocol/protocolVersion"],
        "Mcp-Method": "tools/call", "Mcp-Name": name,
    })
    try:
        with urlopen(request, timeout=30) as reply:
            wire = json.load(reply)
    except HTTPError as error:
        raise RuntimeError(f"{name}: HTTP {error.code}: {error.read(2000).decode(errors='replace')}") from error
    result = wire.get("result", {})
    require(not result.get("isError") and "structuredContent" in result, f"{name}: {wire}")
    return result["structuredContent"]


def answers(native, session):
    return sum(
        m.get("type") == "assistant" and m.get("finish") == "stop"
        and any(part.get("text") == ANSWER for part in m.get("content", []))
        for m in messages(native, session)
    )


def jobs(native, session):
    return call(native, f"/api/experimental/job?sessionID={session}&kind=shell")


def shell_exited(pidfd, timeout_ms):
    poll = select.poll()
    poll.register(pidfd, select.POLLIN)
    return bool(poll.poll(timeout_ms))


def probe(native, mcp, project, providers, stack):
    sessions, handles = {}, {}
    for case in CASES:
        sessions[case] = session = call(native, "/api/session", {
            "title": f"Background shell fixture: {case}", "location": {"directory": str(project)},
            "model": {"providerID": f"fixture-{case}", "id": MODEL},
        })["id"]
        call(native, f"/api/session/{session}/prompt", {"text": "Run the fixture shell and answer."})

    for case, session in sessions.items():
        wait_for(f"{case}: initial answer or idle marker missing", lambda: (
            answers(native, session) == 1 and
            any(m.get("type") == "idle" for m in messages(native, session))
        ))
        listed = jobs(native, session)
        require(len(listed) == 1 and listed[0]["status"] == "running",
                f"{case}: expected one shell job after the answer, got {listed}")
        handles[case] = handle = os.pidfd_open(int((project / f"{case}.pid").read_text()))
        stack.callback(os.close, handle)
        require(not shell_exited(handle, 0), f"{case}: fixture process already exited")
        require(providers[case].count == 2, f"{case}: expected a tool call and a final answer")

    refs, ended = {}, {}
    for case in ("archive", "stop"):
        refs[case] = tool(mcp, "session_register", instance_ref=INSTANCE, native_session_id=sessions[case],
                          request_key=f"register-{case}")["session_ref"]
        stopped = tool(mcp, f"session_{case}", session_ref=refs[case], request_key=f"quiet-{case}")
        print(json.dumps({"case": case, "receipt": stopped}), flush=True)
        require(stopped.get("effect") == "confirmed"
                and stopped.get("background_jobs") == {"status": "stopped"},
                f"{case}: cleanup was not confirmed")
        require(shell_exited(handles[case], 3000), f"{case}: the native shell process survived")
        ended[case] = time.monotonic()
        require(not jobs(native, sessions[case]), f"{case}: the native shell job is still listed")

    (project / "natural.release").touch()
    signal.pidfd_send_signal(handles["external"], signal.SIGTERM)
    for case in ("natural", "external"):
        require(shell_exited(handles[case], 3000), f"{case}: control shell did not exit")
        wait_for(f"{case}: command exit did not start a new turn", lambda: answers(native, sessions[case]) > 1)

    # The observation deadline is measured from the confirmed process exit (not
    # from a guessed command duration). The controls prove wakeups were enabled.
    deadline = max(ended.values()) + 60
    while time.monotonic() < deadline:
        for case in ended:
            require(providers[case].count == 2, f"{case}: a new model request followed shell exit")
        time.sleep(min(0.2, max(0, deadline - time.monotonic())))

    for case, session in sessions.items():
        turns = answers(native, session) - 1
        requests = providers[case].count - 2
        expected = 0 if case in ended else 1
        require(turns == requests == expected and not jobs(native, session),
                f"{case}: turns={turns}, requests={requests}, expected={expected}; jobs={jobs(native, session)}")
        print(f"{case}: new turns={turns}; model requests={requests}; process and job gone", flush=True)

    restored = tool(mcp, "session_archive", session_ref=refs["archive"], request_key="restore", archived=False)
    require(restored.get("effect") == "confirmed" and restored.get("archived") is False,
            f"unarchive failed: {restored}")
    for case in ended:
        call(native, f"/api/session/{sessions[case]}/prompt", {"text": "A person sends a new message."})
        wait_for(f"{case}: new human input could not start a turn", lambda: answers(native, sessions[case]) == 2)
    print("60 s without wake after stop and archive; a human message after stop and after unarchive was answered", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--opencode", type=Path, required=True)
    parser.add_argument("--herder", type=Path, required=True)
    parser.add_argument("--schema-dir", type=Path, required=True)
    args = parser.parse_args()
    require(os.environ.get("HERDER_FIXTURE_PARENT_NET") not in (None, namespace())
            and {name for _, name in socket.if_nameindex()} == {"lo"}, "use tests/native/launch.py")
    os.umask(0o077)
    root = Path("/herder-owner-home")
    project = root / "project"
    project.mkdir()
    script = project / "fixture-shell"
    script.write_text(
        '#!/bin/sh\n'
        'printf "%s\\n" "$$" > "$1.tmp"\nmv "$1.tmp" "$1.pid"\n'
        'if [ "$1" = natural ]; then\n'
        '  while [ ! -e natural.release ]; do sleep 0.1; done\n'
        '  echo fixture-watch-ended\n'
        'else\n  exec sleep 240\nfi\n'
    )
    script.chmod(0o700)
    env = dict(os.environ, OPENCODE_SERVER_PASSWORD=PASSWORD,
               OPENCODE_DISABLE_AUTOUPDATE="1", OPENCODE_DISABLE_MODELS_FETCH="1")
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        endpoint = f"http://127.0.0.1:{listener.getsockname()[1]}"
    with ExitStack() as stack:
        handlers = {case: provider_handler(threading.Event(), threading.Event(), f"./fixture-shell {case}",
                                           project / f"{case}.pid") for case in CASES}
        providers = {f"fixture-{case}": provider(stack.enter_context(http_fixture(handler)), PASSWORD, [MODEL])
                     for case, handler in handlers.items()}
        (project / "opencode.json").write_text(json.dumps({
            "autoupdate": False, "model": f"fixture-natural/{MODEL}", "provider": providers,
            "permissions": [{"action": "shell", "resource": "*", "effect": "allow"}],
        }))
        stack.enter_context(opencode(args.opencode, project, endpoint, env, root / "opencode.log"))
        mcp = stack.enter_context(herder(args.herder, root, args.schema_dir, project, endpoint))
        probe(endpoint, mcp, project, handlers, stack)


if __name__ == "__main__":
    main()
