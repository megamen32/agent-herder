#!/usr/bin/env python3
"""Four real OpenCode shell-completion cases with a fake model and isolated state."""

import argparse
import base64
from collections import Counter
from contextlib import contextmanager, nullcontext
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import threading
import time
from urllib.request import Request, urlopen

from codex_recovery_stand import (
    MCP_META, http_fixture, make_authority, model_fixture, namespace,
    owner_client, private_write, require, session_tool, wait_for,
)
from opencode_recovery_stand import INSTANCE, call, opencode, provider

CASES = ("untouched", "archive", "stop", "external-kill")
ANSWER = "fixture answer"
FOLLOWUP = "fixture human follow-up"


def model_handler(project, requests, wakes, lock):
    fixture = model_fixture()
    followup_shell_started = False

    class Model(fixture.Handler):
        def chat(self, request, sequence):
            nonlocal followup_shell_started
            case = request["model"]
            messages = json.dumps(request["messages"])
            with lock:
                requests[case] += 1
                first = requests[case] == 1
                followup_shell = case == "stop" and FOLLOWUP in messages and not followup_shell_started
                if followup_shell:
                    followup_shell_started = True
                if "<background-result " in messages:
                    wakes[case] += 1
            delta = {"role": "assistant", "content": FOLLOWUP if FOLLOWUP in messages else ANSWER}
            finish = "stop"
            if first or followup_shell:
                require("shell" in fixture.tool_names(request), "fixture lacks native shell")
                job = "stop-followup" if followup_shell else case
                command = (f"echo $$ > {project}/{job}.pid; "
                           f"while [ ! -e {project}/{job}.release ]; do sleep 0.1; done")
                delta = {"role": "assistant", "tool_calls": [{
                    "index": 0, "id": f"call_{job}", "type": "function",
                    "function": {"name": "shell", "arguments": json.dumps({
                        "command": command, "background": True,
                    })},
                }]}
                finish = "tool_calls"
            chunks = ({"delta": delta, "finish_reason": None},
                      {"delta": {}, "finish_reason": finish})
            body = "".join("data: " + json.dumps({
                "id": f"fixture-{sequence}", "object": "chat.completion.chunk",
                "created": 0, "model": case, "choices": [dict(choice, index=0)],
            }) + "\n\n" for choice in chunks) + "data: [DONE]\n\n"
            return self.reply(200, "text/event-stream", body.encode())

    return Model


def write_native(endpoint, path, method, status, body=None):
    request = Request(endpoint + path, method=method,
                      headers={"Authorization": "Basic " + base64.b64encode(
                          b"opencode:fixture-only").decode(), "Content-Type": "application/json"},
                      data=json.dumps(body).encode() if body is not None else None)
    with urlopen(request, timeout=10) as response:
        require(response.status == status, f"unexpected {method} {path}: {response.status}")


def jobs(endpoint, sid):
    return call(endpoint, f"/api/experimental/job?sessionID={sid}&kind=shell&status=running")


def answered(endpoint, sid, answer):
    return any(m["type"] == "assistant" and m.get("finish") == "stop"
               and any(p.get("text") == answer for p in m.get("content", []))
               for m in call(endpoint, f"/api/session/{sid}/message?limit=30"))


def mcp(owner, name, ref, **options):
    key = f"fixture-{name}-{options.get('archived', '')}"
    reply = owner.request("tools/call", {"_meta": MCP_META, "name": f"session_{name}",
                          "arguments": {"session_ref": ref, "request_key": key, **options}})
    require(not reply.get("isError"), f"{name} failed: {reply}")
    return reply["structuredContent"]


class HttpOwner:
    def __init__(self, base):
        self.base = base

    def request(self, method, params):
        request = Request(self.base + "/mcp", headers={
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            "MCP-Protocol-Version": MCP_META["io.modelcontextprotocol/protocolVersion"],
            "Mcp-Method": method, "Mcp-Name": params["name"],
        }, data=json.dumps({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }).encode())
        with urlopen(request, timeout=30) as response:
            value = json.load(response)
        require("result" in value, f"HTTP MCP request failed: {value}")
        return value["result"]


@contextmanager
def http_owner(binary, profile, env, root):
    log = root / "herder-http.log"
    marker = "herder-http: listening on 127.0.0.1:"
    with log.open("wb") as output, subprocess.Popen([
        str(binary), "--listen", "127.0.0.1:0", "--trusted-owner-profile", str(profile),
    ], env=env, stdin=subprocess.DEVNULL, stdout=output, stderr=output) as child:
        def ready():
            lines = log.read_text(errors="replace").splitlines()
            require(child.poll() is None, f"herder-http exited: {lines}")
            return next((line[len(marker):].strip() for line in lines if line.startswith(marker)), None)

        try:
            port = wait_for("herder-http did not listen", ready, seconds=25)
            require(port.isdecimal(), f"unexpected herder-http port: {port!r}")
            yield HttpOwner(f"http://127.0.0.1:{port}")
        except Exception:
            print(log.read_text(errors="replace"), flush=True)
            raise
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


def owner_fixture(args, root, project, endpoint, env):
    if not (args.core or args.http):
        return nullcontext(None)
    gate, database = make_authority(root, args.schema_dir)
    profile = root / "profile.json"
    private_write(profile, json.dumps({
        "database": str(database), "gate": str(gate), "generation": "fixture",
        "owner": {"kind": "opencode", "principal": "fixture-owner", "node": "fixture-node",
                  "instance": INSTANCE, "code_home": str(root), "cwd": str(project),
                  "executable": "/usr/bin/true", "ahap_base_url": endpoint,
                  "ahap_env": {"AHAP_OPENCODE_PASSWORD": "fixture-only"}},
    }))
    if args.http:
        return http_owner(args.http, profile, env, root)
    return owner_client(args.core, profile, env)


def probe(endpoint, project, owner, requests, wakes, lock):
    def counts(counter):
        with lock:
            return dict(counter)

    schema = call(endpoint, "/openapi.json")
    cancel = schema["paths"]["/api/experimental/job/{id}/cancel"]["post"]
    require(any(p["in"] == "query" and p["name"] == "quiet" for p in cancel["parameters"]),
            "native API does not advertise quiet cancel")
    sessions, pids, job_ids, refs = {}, {}, {}, {}
    for case in CASES:
        sid = call(endpoint, "/api/session", {"title": case,
                   "model": {"providerID": "fixture", "id": case}})["id"]
        sessions[case] = sid
        call(endpoint, f"/api/session/{sid}/prompt", {"text": "Start the fixture background command."})
        wait_for(f"{case} never answered and went idle", lambda: answered(endpoint, sid, ANSWER)
                 and sid not in call(endpoint, "/api/session/active"), seconds=25)
        pid_file = project / f"{case}.pid"
        wait_for(f"{case} did not launch its command", lambda: pid_file.exists() and pid_file.stat().st_size)
        pids[case] = int(pid_file.read_text())
        rows = jobs(endpoint, sid)
        require(len(rows) == 1 and rows[0]["sessionID"] == sid, f"{case}: shell not running")
        job_ids[case] = rows[0]["id"]
        if owner and case in ("stop", "archive"):
            refs[case] = session_tool(owner, action="register", instance_ref=INSTANCE,
                                      native_session_id=sid, request_key=f"register-{sid}")["session_ref"]

    baseline = counts(requests)
    receipts = {}
    for case in ("stop", "archive"):
        if owner:
            receipt = receipts[case] = mcp(owner, case, refs[case])
            require(receipt.get("background_commands", {}).get("state") == "none_running_observed",
                    f"{case} did not verify background cleanup: {receipt}")
            require(receipt.get("hold") == "active" if case == "stop"
                    else receipt.get("archived") is True, f"wrong receipt: {receipt}")
        else:
            if case == "archive":
                write_native(endpoint, f"/api/session/{sessions[case]}", "PATCH", 204, {"archived": True})
            write_native(endpoint, f"/api/experimental/job/{job_ids[case]}/cancel?quiet=true", "POST", 204)

    (project / "untouched.release").touch()
    os.kill(pids["external-kill"], signal.SIGTERM)
    for case in CASES:
        wait_for(f"{case}: background process or running job survived",
                 lambda: not Path(f"/proc/{pids[case]}").exists() and not jobs(endpoint, sessions[case]),
                 seconds=15)
    for case in ("untouched", "external-kill"):
        wait_for(f"{case}: control did not wake the fake model",
                 lambda: counts(wakes).get(case, 0) > 0)

    time.sleep(60)
    final = counts(requests)
    for case in CASES:
        delta = final[case] - baseline[case]
        print(f"{case}: process gone; running jobs=0; extra model requests={delta}", flush=True)
        require(delta == (0 if case in ("archive", "stop") else 1), f"{case}: wrong wake count")

    if owner:
        require(mcp(owner, "archive", refs["archive"], archived=False).get("archived") is False,
                "Herder did not unarchive the session")
    else:
        write_native(endpoint, f"/api/session/{sessions['archive']}", "PATCH", 204, {"archived": False})
    for case in ("archive", "stop"):
        sid = sessions[case]
        call(endpoint, f"/api/session/{sid}/prompt", {"text": FOLLOWUP})
        wait_for(f"{case}: human prompt did not work", lambda: answered(endpoint, sid, FOLLOWUP))
    print("New human prompts worked after stop and after unarchive.", flush=True)
    sid = sessions["stop"]
    rows = wait_for("the new human turn did not start a shell", lambda: jobs(endpoint, sid))
    require(len(rows) == 1 and rows[0]["id"] != job_ids["stop"], "not a new shell")
    new_job = rows[0]["id"]
    try:
        if owner:
            replay = mcp(owner, "stop", refs["stop"])
            require(replay.get("background_commands") == receipts["stop"]["background_commands"],
                    f"same stop key did not return the original background receipt: {replay}")
            require([row["id"] for row in jobs(endpoint, sid)] == [new_job],
                    "repeating the old stop cancelled the new human turn's shell")
            print("Old stop key returned its receipt without cancelling the new shell.", flush=True)
    finally:
        write_native(endpoint, f"/api/experimental/job/{new_job}/cancel?quiet=true", "POST", 204)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--opencode", type=Path, required=True)
    herder = parser.add_mutually_exclusive_group()
    herder.add_argument("--http", type=Path, help="Drive the real herder-http MCP endpoint")
    herder.add_argument("--core", type=Path, help="Drive the Herder MCP tools over stdio")
    parser.add_argument("--schema-dir", type=Path)
    args = parser.parse_args()
    require(bool(args.core or args.http) == bool(args.schema_dir),
            "--http or --core requires --schema-dir and vice versa")
    require(os.environ.get("HERDER_FIXTURE_PARENT_NET") not in (None, namespace())
            and {name for _, name in socket.if_nameindex()} == {"lo"}, "use tests/native/launch.py")
    os.umask(0o077)
    root = Path("/herder-owner-home")
    project = root / "project"
    project.mkdir()
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        endpoint = f"http://127.0.0.1:{listener.getsockname()[1]}"
    requests, wakes, lock = Counter(), Counter(), threading.Lock()
    env = dict(os.environ, OPENCODE_SERVER_PASSWORD="fixture-only", OPENCODE_DISABLE_AUTOUPDATE="1",
               OPENCODE_DISABLE_MODELS_FETCH="1")
    with http_fixture(model_handler(project, requests, wakes, lock)) as url:
        private_write(project / "opencode.json", json.dumps({
            "autoupdate": False, "model": "fixture/untouched",
            "provider": {"fixture": provider(url, "fixture-only", list(CASES))},
            "permissions": [{"action": "shell", "resource": "*", "effect": "allow"}],
        }))
        with opencode(args.opencode, project, endpoint, env, root / "opencode.log"):
            with owner_fixture(args, root, project, endpoint, env) as owner:
                print("boundary: " + ("herder-http MCP" if args.http else
                                      "Herder stdio MCP" if owner else "native API only"), flush=True)
                probe(endpoint, project, owner, requests, wakes, lock)


if __name__ == "__main__":
    main()
