#!/usr/bin/env python3
"""Docs/CI boundary check: run stop and archive through isolated herder-http."""
import argparse
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import threading
import time
from urllib.error import URLError
from urllib.request import Request, urlopen

from codex_recovery_stand import MCP_META, http_fixture, make_authority, namespace, private_write, require, wait_for
from opencode_hand_out_watch_probe import ANSWER, provider_handler
from opencode_mcp_create_stand import stats
from opencode_recovery_stand import call, messages, opencode, provider

CASES = ("untouched", "archive", "stop", "external-sigterm")
INSTANCE = "opencode-stop-fixture"


def address():
    with socket.socket() as port:
        port.bind(("127.0.0.1", 0))
        return f"127.0.0.1:{port.getsockname()[1]}"


@contextmanager
def herder(binary, profile, listen, env, log):
    with log.open("wb") as output:
        child = subprocess.Popen([str(binary), "--listen", listen, "--trusted-owner-profile", str(profile)],
                                 env=env, stdout=output, stderr=output)
        try:
            def ready():
                require(child.poll() is None, log.read_text())
                try:
                    with urlopen(f"http://{listen}/health", timeout=1):
                        return True
                except URLError as error:
                    # An HTTP response (including a health route absent on an
                    # older build) proves the already spawned listener is ready.
                    return hasattr(error, "code")
            wait_for("isolated Herder HTTP listener did not start", ready)
            yield "http://" + listen
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


def tool(origin, name, **args):
    payload = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"_meta": MCP_META, "name": name, "arguments": args}}).encode()
    req = Request(origin + "/mcp", data=payload, headers={
        "Content-Type": "application/json", "Accept": "application/json, text/event-stream",
        "MCP-Protocol-Version": "2026-07-28", "Mcp-Method": "tools/call", "Mcp-Name": name,
    })
    with urlopen(req, timeout=30) as reply:
        body = reply.read().decode()
    if body.startswith("event:"):
        body = next(line[6:] for line in body.splitlines() if line.startswith("data: "))
    result = json.loads(body)["result"]
    require(not result.get("isError"), f"{name} failed: {result}")
    return result["structuredContent"]


def start_fixture(endpoint, project, name):
    session = call(endpoint, "/api/session", {"title": f"Stop boundary: {name}",
                   "location": {"directory": str(project)},
                   "model": {"providerID": f"fixture-{name}", "id": "herder-test"}})["id"]
    call(endpoint, f"/api/session/{session}/prompt", {"text": "Start the fixture background command."})

    def answered():
        rows = messages(endpoint, session)
        return (any(row.get("type") == "idle" for row in rows) and
                any(row.get("type") == "assistant" and row.get("finish") == "stop" and
                    any(part.get("text") == ANSWER for part in row.get("content", [])) for row in rows))
    wait_for(f"{name}: no terminal model answer", answered, seconds=30)
    pid = int((project / f"{name}.pid").read_text())
    require(alive(pid), f"{name}: no live fixture process before the operation")
    return session, pid


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def running(endpoint, session):
    return call(endpoint, f"/api/experimental/job?sessionID={session}&kind=shell&status=running")


def run(endpoint, origin, project, models):
    sessions = {case: start_fixture(endpoint, project, case) for case in CASES}
    before = {case: stats(url.removesuffix("/v1"))["requests"] for case, url in models.items()}
    for case, (session, _) in sessions.items():
        require(before[case] == 2 and len(running(endpoint, session)) == 1, f"{case}: invalid baseline")
    receipts, refs = {}, {}
    for case in ("archive", "stop"):
        session, _ = sessions[case]
        ref = tool(origin, "session_register", instance_ref=INSTANCE, native_session_id=session,
                   request_key=f"register-{case}")["session_ref"]
        refs[case] = ref
        args = {"session_ref": ref, "request_key": case}
        name = f"session_{case}"
        receipts[case] = tool(origin, name, **args)
        require(tool(origin, name, **args) == receipts[case], f"{case}: not an idempotent read-back")
        print(f"{case}: {json.dumps(receipts[case])}", flush=True)

    # Snapshot before releasing either control. If STOP or archive did not kill
    # their commands, let them end naturally to show whether they also wake.
    cleaned = {case: not alive(sessions[case][1]) and not running(endpoint, sessions[case][0])
               for case in ("archive", "stop")}
    for case in ("untouched", "archive", "stop"):
        (project / f"{case}.release").touch()
    os.kill(sessions["external-sigterm"][1], signal.SIGTERM)
    wait_for("fixture commands did not end", lambda: all(not alive(pid) for _, pid in sessions.values()))
    time.sleep(60)  # Deliberate negative-observation window, not synchronization.
    deltas = {case: stats(url.removesuffix("/v1"))["requests"] - before[case] for case, url in models.items()}
    print(json.dumps({"post_answer_model_requests": deltas, "gone_before_release": cleaned}), flush=True)
    require(deltas == dict(zip(CASES, (1, 0, 0, 1))) and all(cleaned.values()),
            "Expected one new turn only in each control, and native cleanup before release")
    require(all(r.get("background_commands") == "none_running" for r in receipts.values()),
            "The receipts did not report completed background cleanup")
    require(receipts["stop"].get("hold") == "active" and receipts["archive"].get("archived") is True,
            "The receipts did not confirm the requested session state")

    # A real person's prompt is different from a job-completion wake.
    restored = tool(origin, "session_archive", session_ref=refs["archive"],
                    request_key="restore-archive", archived=False)
    require(restored.get("archived") is False, f"unarchive failed: {restored}")
    for case in ("stop", "archive"):
        session, _ = sessions[case]
        call(endpoint, f"/api/session/{session}/prompt", {"text": "A later prompt from a person."})
        wait_for(f"{case}: person could not start a later turn",
                 lambda: stats(models[case].removesuffix("/v1"))["requests"] == before[case] + 1)
    print("Both stopped and unarchived sessions accepted a later person prompt.", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--opencode", type=Path, required=True)
    parser.add_argument("--http", type=Path, required=True)
    parser.add_argument("--schema-dir", type=Path, required=True)
    args = parser.parse_args()
    require(os.environ.get("HERDER_FIXTURE_PARENT_NET") not in (None, namespace())
            and {name for _, name in socket.if_nameindex()} == {"lo"}, "run via tests/native/launch.py")
    os.umask(0o077)
    root = Path("/herder-owner-home")
    project = root / "project"
    project.mkdir()
    with ExitStack() as stack:
        models = {}
        for case in CASES:
            shell = project / f"{case}.sh"
            shell.write_text(f'#!/bin/sh\necho "$$" > {case}.pid\n'
                             f'while [ ! -e {case}.release ]; do sleep 0.1; done\necho fixture-watch-ended\n')
            shell.chmod(0o700)
            handler = provider_handler(threading.Event(), threading.Event(), f"./{case}.sh", project / f"{case}.pid")
            models[case] = stack.enter_context(http_fixture(handler))
        private_write(project / "opencode.json", json.dumps({
            "autoupdate": False, "model": "fixture-untouched/herder-test",
            "provider": {f"fixture-{case}": provider(url, "fixture-only", ["herder-test"])
                         for case, url in models.items()},
            "permissions": [{"action": "shell", "resource": "*", "effect": "allow"}],
        }))
        endpoint = "http://" + address()
        gate, database = make_authority(root, args.schema_dir)
        profile = root / "profile.json"
        private_write(profile, json.dumps({"database": str(database), "gate": str(gate),
            "generation": "fixture", "owner": {
                "kind": "opencode", "principal": "fixture-owner", "node": "fixture-node",
                "instance": INSTANCE, "code_home": str(root), "cwd": str(project),
                "executable": "/usr/bin/true", "ahap_base_url": endpoint,
                "ahap_env": {"AHAP_OPENCODE_PASSWORD": "fixture-only"},
            }}))
        env = dict(os.environ, OPENCODE_SERVER_PASSWORD="fixture-only",
                   OPENCODE_DISABLE_AUTOUPDATE="1", OPENCODE_DISABLE_MODELS_FETCH="1")
        stack.enter_context(opencode(args.opencode, project, endpoint, env, root / "opencode.log"))
        origin = stack.enter_context(herder(args.http, profile, address(), env, root / "herder.log"))
        run(endpoint, origin, project, models)


if __name__ == "__main__":
    main()
