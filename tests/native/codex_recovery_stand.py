#!/usr/bin/env python3
"""Prove real Codex crash and quota recovery with a disposable shared Unix socket.

Build herder_native_stdio from the worktree, then pass it as --owner and pass
the installed official Codex ELF as --codex. Linux Bubblewrap, user/network
namespaces and Python websocket-client are required. The failed thread must be
unloaded: Codex can ignore resume overrides when reattaching to a warm thread.
The profile and quota backups stay inside the sandbox.
"""

import argparse
from contextlib import ExitStack, closing, contextmanager
from datetime import datetime, timedelta, timezone
import fcntl
import hashlib
import importlib.util
import json
import os
import re
from pathlib import Path
import secrets
import shutil
import signal
import socket
import sqlite3
import stat
import subprocess
import sys
import threading
import time
import urllib.request
from http.server import ThreadingHTTPServer


INSTANCE = "shared-codex-fixture"
SOURCE_PROVIDER = "opencodex"
FALLBACK_PROVIDER = "fixture-omniroute"
FALLBACK_MODEL = "codex/gpt-5.6-luna"
ACCOUNT = "authorized-fixture-account"
OTHER_ACCOUNT = "other-fixture-account"
SOURCE_MODEL = "source-429-fixture"
CRASH_MODEL = "source-restart-fixture"
MCP_META = {
    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
    "io.modelcontextprotocol/clientCapabilities": {},
    "io.modelcontextprotocol/clientInfo": {"name": "codex-recovery-fixture", "version": "1"},
}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def goal_blocked_by_failed_turn(thread, turn, active_goal, blocked_goal, failed):
    # In this fixture the thread is fresh, and no goal writer exists between the
    # last active goal/set response and the terminal error. The public goal API
    # exposes threadId/objective/createdAt, not the internal goal_id.
    try:
        if (
            active_goal["status"] != "active"
            or blocked_goal["status"] != "blocked"
            or failed["status"] != "failed"
            or failed["id"] != turn
            or active_goal["threadId"] != thread
            or blocked_goal["threadId"] != thread
            or blocked_goal["objective"] != active_goal["objective"]
            or blocked_goal["createdAt"] != active_goal["createdAt"]
        ):
            return False
        times = (
            failed["startedAt"],
            active_goal["createdAt"],
            active_goal["updatedAt"],
            blocked_goal["updatedAt"],
            failed["completedAt"],
        )
        # The pinned Codex terminal error hook updates the goal before sampling
        # completion. Both API timestamps are Unix seconds, so compare the
        # causal interval rather than requiring the two clock samples to match.
        return all(type(value) is int for value in times) and all(
            earlier <= later for earlier, later in zip(times, times[1:])
        )
    except (KeyError, TypeError):
        return False


def namespace():
    info = os.stat("/proc/self/ns/net")
    return f"{info.st_dev}:{info.st_ino}"


def private_write(path, text):
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as out:
        out.write(text)


def digest(path):
    with path.open("rb") as stream:
        sha = hashlib.sha256()
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            sha.update(block)
        return sha.hexdigest()


def wait_for(description, check, seconds=20):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(0.1)
    raise TimeoutError(description)


@contextmanager
def http_fixture(handler):
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        server.scenario = "text"
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/v1"
        finally:
            server.shutdown()
            thread.join()


def model_fixture():
    path = Path(__file__).with_name("test-model-server.py")
    spec = importlib.util.spec_from_file_location("fixture_model", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def model_providers(source_token, fallback_token, module, *, throttled=False):
    class Source(module.Handler):
        statuses = []
        expected_error = ({"responseTooManyFailedAttempts": {"httpStatusCode": 429}}
                          if throttled else "usageLimitExceeded")
        crash_requests = 0
        crash_entered = threading.Event()
        crash_release = threading.Event()

        def send_responses(self, request, sequence):
            if (request.get("model") == CRASH_MODEL
                    and self.headers.get("Authorization") == f"Bearer {source_token}"):
                Source.crash_requests += 1
                if Source.crash_requests == 1:
                    Source.crash_entered.set()
                    Source.crash_release.wait(20)
                    return
                return super().send_responses(request, sequence)
            authorized = (request.get("model") == SOURCE_MODEL
                          and self.headers.get("Authorization") == f"Bearer {source_token}")
            status = 429 if authorized else 403
            self.statuses.append(status)
            error = {"error": {"type": "usage_limit_reached", "plan_type": "pro",
                               "message": "Isolated source quota exhausted"}}
            if throttled:
                error = {"error": {"message": "Too many requests"}}
            return self.reply(status, "application/json", json.dumps(error).encode())

    class Fallback(module.Handler):
        accepted = []

        def send_responses(self, request, sequence):
            if (request.get("model") != FALLBACK_MODEL
                    or self.headers.get("Authorization") != f"Bearer {fallback_token}"):
                return self.reply(403, "text/plain", b"fixture route rejected")
            self.accepted.append(request["model"])
            return super().send_responses(request, sequence)

    return Source, Fallback


def make_authority(root, migrations):
    gate, database = root / "gate", root / "herder.sqlite"
    gate.touch(mode=0o600, exist_ok=False)
    database.touch(mode=0o600, exist_ok=False)
    with closing(sqlite3.connect(database)) as conn:
        conn.create_function("herder_writer_version", 0, lambda: 3, deterministic=True)
        for sql in ["schema.sql", "migration_v1_v2.sql", "migration_v2_v3.sql"]:
            conn.executescript("BEGIN;\n" + (migrations / sql).read_text() + "\nCOMMIT;")
        g, d = gate.stat(), database.stat()
        conn.execute(
            "INSERT INTO humanstop_authority VALUES (1, ?, ?, ?, ?, ?, ?)",
            ("fixture", g.st_dev, g.st_ino, d.st_dev, d.st_ino, datetime.now(timezone.utc).isoformat()),
        )
        conn.commit()
    return gate, database


def quota_backup(destination, token, allowed_account):
    """Back up a synthetic OmniRoute schema with two independently cached accounts."""
    with closing(sqlite3.connect(":memory:")) as staging:
        staging.executescript("""
            CREATE TABLE api_keys (
                id TEXT PRIMARY KEY, key_hash TEXT, expires_at TEXT, revoked_at TEXT,
                is_active INTEGER DEFAULT 1, is_banned INTEGER DEFAULT 0,
                model_access_mode TEXT, allowed_connections TEXT, allowed_models TEXT,
                blocked_models TEXT, allowed_quotas TEXT, auto_resolve INTEGER DEFAULT 0,
                forced_model TEXT
            );
            CREATE TABLE provider_connections (id TEXT PRIMARY KEY, provider TEXT, is_active INTEGER);
            CREATE TABLE key_value (
                namespace TEXT, key TEXT, value TEXT, PRIMARY KEY (namespace, key)
            );
            CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT);
            CREATE TABLE model_combo_mappings (combo_id TEXT, pattern TEXT, enabled INTEGER);
            CREATE TABLE reasoning_routing_rules (
                scope TEXT, api_key_id TEXT, connection_id TEXT, model_pattern TEXT,
                target_kind TEXT, enabled INTEGER
            );
        """)
        staging.execute(
            """INSERT INTO api_keys
               (id, key_hash, model_access_mode, allowed_connections, allowed_models)
               VALUES ('fixture-key', ?, 'restricted', ?, ?)""",
            (hashlib.sha256(token.encode()).hexdigest(), json.dumps([allowed_account]),
             json.dumps([FALLBACK_MODEL])),
        )
        now = datetime.now(timezone.utc)
        window = {"used": 25, "remaining": 75, "total": 100, "unlimited": False,
                  "resetAt": (now + timedelta(hours=1)).isoformat()}
        cache = json.dumps({"source": "manual", "fetchedAt": now.isoformat(),
                            "quotas": {"session": window, "weekly": window}})
        for account in (ACCOUNT, OTHER_ACCOUNT):
            staging.execute("INSERT INTO provider_connections VALUES (?, 'codex', 1)", (account,))
            staging.execute("INSERT INTO key_value VALUES ('providerLimitsCache', ?, ?)", (account, cache))
        staging.commit()
        with closing(sqlite3.connect(destination)) as backup:
            staging.backup(backup)
    destination.chmod(0o400)


@contextmanager
def codex_server(binary, endpoint, env, project):
    with subprocess.Popen(
        [binary, "app-server", "--listen", f"unix://{endpoint}"], env=env, cwd=project,
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    ) as daemon:
        def listening():
            require(daemon.poll() is None, f"isolated Codex server exited: {daemon.returncode}")
            return endpoint.is_socket()

        try:
            wait_for("isolated Codex socket did not become ready", listening, seconds=8)
            yield daemon
        finally:
            if daemon.poll() is None:
                daemon.send_signal(signal.SIGINT)
                try:
                    daemon.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    daemon.kill()
                    daemon.wait(timeout=3)


@contextmanager
def native_client(endpoint, home):
    import websocket

    with socket.socket(socket.AF_UNIX) as transport:
        transport.settimeout(6)
        transport.connect(str(endpoint))
        with closing(websocket.create_connection(
            "ws://localhost/rpc", socket=transport, timeout=6, suppress_origin=True
        )) as ws:
            next_id = 0
            completions = {}

            def receive(deadline):
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("native Codex read deadline elapsed")
                ws.settimeout(remaining)
                message = json.loads(ws.recv())
                if message.get("method") == "turn/completed":
                    params = message["params"]
                    completions[(params["threadId"], params["turn"]["id"])] = params["turn"]
                return message

            def call(method, params):
                nonlocal next_id
                next_id += 1
                ws.send(json.dumps({"id": next_id, "method": method, "params": params}))
                deadline = time.monotonic() + 6
                while True:
                    message = receive(deadline)
                    if message.get("id") != next_id:
                        continue
                    require("error" not in message, f"native {method} error: {message.get('error')}")
                    return message["result"]

            def wait_for_turn(thread, turn):
                deadline = time.monotonic() + 20
                while (thread, turn) not in completions:
                    receive(deadline)
                return completions.pop((thread, turn))

            response = call("initialize", {
                "clientInfo": {"name": "codex-recovery-native-observer", "version": "1"},
                "capabilities": {"experimentalApi": True},
            })
            require(response.get("codexHome") == str(home), "unexpected native Codex home")
            ws.send(json.dumps({"method": "initialized", "params": {}}))
            yield call, wait_for_turn


def turns(call, session):
    return call("thread/turns/list", {"threadId": session, "limit": 8,
                                    "itemsView": "full", "sortDirection": "asc"})["data"]


def seed_failure(call, wait_for_turn, project, source):
    thread = call("thread/start", {"cwd": str(project)})["thread"]["id"]
    turn = call("turn/start", {"threadId": thread, "input": [
        {"type": "text", "text": "Synthetic quota recovery check. Reply without using tools."},
    ]})["turn"]["id"]

    failed = wait_for_turn(thread, turn)
    require(failed["status"] == "failed" and failed["completedAt"] >= failed["startedAt"],
            "terminal turn identity or timing mismatch")
    failure = failed["error"]["codexErrorInfo"]
    require(failure == source.expected_error, f"unexpected Codex terminal failure: {failure}")
    require(source.statuses == [429] and source.count == 1, "expected exactly one local HTTP 429")
    print(json.dumps({"phase": "terminal_429", "thread": thread, "turn": turn,
                      "native_error": failure, "http_status": 429}), flush=True)
    return thread, turn


def receipt_rows(database):
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as conn:
        return conn.execute(
            """SELECT b.native_session_id, i.state, i.native_receipt, t.result_json
               FROM intents i JOIN session_bindings b ON b.session_ref=i.target
               JOIN tasks t ON t.task_id=i.task_id
               WHERE i.request_key LIKE 'codex-recovery:%'"""
        ).fetchall()


def staged_rows(database, native_id):
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as conn:
        return conn.execute(
            """SELECT i.request_key, i.state, i.native_receipt FROM intents i
               JOIN session_bindings b ON b.session_ref=i.target
               WHERE b.native_session_id=? AND i.request_key LIKE 'codex-recovery:%'""",
            (native_id,),
        ).fetchall()


def thread_fields(thread):
    return {**{key: thread.get(key) for key in ("id", "cwd", "modelProvider", "status")},
            "model_present": "model" in thread, "model": thread.get("model")}


def diagnose_rejection(read, thread, row):
    diagnostic = json.loads(row[3]) if row[3] else None
    print(json.dumps({"phase": "owner_rejected", "task": diagnostic}), flush=True)
    prior = read("thread/read", {"threadId": thread, "includeTurns": False})["thread"]
    print(json.dumps({"phase": "owner_rejected_thread_read", "thread": thread_fields(prior)}), flush=True)
    raise RuntimeError("owner rejected recovery before turn/start")


def attest_proxies(owner, codex, socket_path):
    tasks = Path(f"/proc/{owner.process.pid}/task")
    children = set()
    for task in tasks.iterdir():
        try:
            children.update((task / "children").read_text().split())
        except FileNotFoundError:
            continue
    commands = [(Path(f"/proc/{pid}/cmdline").read_bytes().decode().rstrip("\0").split("\0")) for pid in children]
    # Recovery, session, workflow readers and create/control each own a proxy.
    require(len(children) == 4, f"expected four independent native Codex proxy processes, got {len(children)}: {commands!r}")
    command = [str(codex), "app-server", "proxy", "--sock", str(socket_path.resolve(strict=True))]
    for pid in children:
        process = Path(f"/proc/{pid}")
        require((process / "exe").samefile(codex), "unexpected Codex proxy binary")
        argv = (process / "cmdline").read_bytes().decode().rstrip("\0").split("\0")
        require(argv == command, f"owner proxy command mismatch: {argv!r}")
    return len(children)


@contextmanager
def owner_client(binary, profile, env):
    from ahap_opencode_stand import RpcProcess

    client = RpcProcess(binary, profile, env)
    try:
        tools = client.request("tools/list", {"_meta": MCP_META})["tools"]
        names = {tool["name"] for tool in tools}
        require({"session_register", "session_messages", "session_stop"} <= names,
                "native flat session tools unavailable")
        yield client
    finally:
        client.close()


@contextmanager
def recovery_service(binary, profile, env):
    process = subprocess.Popen(
        [str(binary), "--run-codex-recovery", str(profile)],
        env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
    )
    try:
        yield process
        require(process.poll() is None, "Codex recovery service exited without a shutdown signal")
    finally:
        if process.poll() is None:
            process.terminate()
        try:
            _, stderr = process.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.communicate()
            raise RuntimeError("Codex recovery service did not stop on SIGTERM")
    require(process.returncode == 0, f"Codex recovery service failed: {stderr.decode(errors='replace')}")


def session_tool(owner, **arguments):
    action = arguments.pop("action")
    names = {"register": "session_register", "messages": "session_messages"}
    name = names[action]
    result = owner.request("tools/call", {"_meta": MCP_META, "name": name, "arguments": arguments})
    require(not result.get("isError"), f"session {action} failed: {result}")
    return result["structuredContent"]


def wait_for_transcript_answer(owner, session_ref, answer, description):
    def visible():
        result = owner.request("tools/call", {
            "_meta": MCP_META, "name": "session_messages",
            "arguments": {"session_ref": session_ref},
        })
        if result.get("isError") and result.get("structuredContent") == {"code": "scope_unavailable", "effect": "none"}:
            # The receipt and transcript readers share the scope with the recovery worker.
            return False
        require(not result.get("isError"), f"session messages failed: {result}")
        return answer in json.dumps(result["structuredContent"])

    wait_for(description, visible, seconds=12)


def checked_transcript(call, session, failure_id):
    current = turns(call, session)
    require(len(current) == 3 and current[0]["id"] == failure_id and current[0]["status"] == "failed"
            and current[1]["status"] == "failed" and current[2]["status"] == "completed"
            and len({turn["id"] for turn in current}) == 3,
            "expected the original failure, failed primary recovery, and completed fallback")
    return current[2]["id"]


def make_owner_profile(root, codex, home, project, socket_path):
    gate, database = make_authority(root, Path("/fixture/store"))
    tripwire = root / "legacy-runner"
    private_write(tripwire, "#!/bin/sh\nexit 99\n")
    tripwire.chmod(0o700)
    binding = {
        "kind": "codex", "principal": "fixture-owner", "node": "fixture-node", "instance": INSTANCE,
        "executable": str(tripwire), "ahap_script": str(tripwire),
        "code_home": str(home), "cwd": str(project),
        "ahap_env": {"AHAP_CODEX_BIN": str(codex), "CODEX_HOME": str(home),
                     "AHAP_CODEX_CWD": str(project), "AHAP_CODEX_SOCKET": str(socket_path)},
    }
    return {"database": str(database), "gate": str(gate), "generation": "fixture", "owner": binding}


def exercise_full_create(root, codex, owner, model_url, answer):
    from ahap_opencode_stand import rpc_tool
    from v1_codex_stand import confirmed_receipt, wait_readback, wait_task
    root.mkdir(mode=0o700)
    home, project = root / "codex-home", root / "project"
    home.mkdir(mode=0o700); project.mkdir(mode=0o700)
    env = {"HOME": str(home), "CODEX_HOME": str(home), "PATH": "/usr/bin:/bin"}
    private_write(home / "config.toml", f'''model = "required-create"
model_provider = "fixture"
approval_policy = "never"
sandbox_mode = "read-only"
[model_providers.fixture]
name = "Required create fixture"
base_url = "{model_url}"
wire_api = "responses"
requires_openai_auth = false
''')
    endpoint = root / "codex.sock"
    with codex_server(codex, endpoint, env, project):
        data = make_owner_profile(root, codex, home, project, endpoint)
        profile = root / "owner.json"; private_write(profile, json.dumps(data))
        arguments = {"instance_ref": INSTANCE, "prompt": "CODEX_REQUIRED_CREATE",
                     "request_key": "codex-required-create"}
        with owner_client(owner, profile, env) as client:
            created = rpc_tool(client, "session_create", arguments)
            require(created.get("resultType") == "task", f"full Codex create returned no task: {created}")
            task = wait_task(client, created["taskId"])
            content = task.get("result", {}).get("structuredContent", {})
            session_ref = content.get("create", {}).get("session_ref")
            receipt = content.get("prompt", {})
            require(isinstance(session_ref, str) and confirmed_receipt(task),
                    f"full Codex create was not confirmed: {task}")
            wait_readback(client, session_ref, ["CODEX_REQUIRED_CREATE"], [receipt])
        with urllib.request.urlopen(model_url.removesuffix("/v1") + "/_stats", timeout=5) as response:
            before_restart = json.load(response)["requests"]
        with owner_client(owner, profile, env) as reopened:
            wait_readback(reopened, session_ref, ["CODEX_REQUIRED_CREATE"], [receipt])
            replay = rpc_tool(reopened, "session_create", arguments)
            require(created["taskId"] in json.dumps(replay) or session_ref in json.dumps(replay),
                    f"full Codex create replay lost its durable result: {replay}")
        with urllib.request.urlopen(model_url.removesuffix("/v1") + "/_stats", timeout=5) as response:
            after_restart = json.load(response)["requests"]
        require(before_restart == after_restart == 1, "Codex create restarted or replayed native work")
    return {"full_create": "confirmed_restart_no_replay", "session_ref": session_ref}


def exercise(root, codex, owner, source_url, fallback_url, source, fallback, answer,
             source_token, fallback_token):
    home, project = root / "codex-home", root / "project"
    home.mkdir(mode=0o700)
    project.mkdir(mode=0o700)
    env = {"HOME": str(home), "CODEX_HOME": str(home), "PATH": "/usr/bin:/bin"}
    native_config = home / "config.toml"
    private_write(native_config, f'''
model = "{SOURCE_MODEL}"
model_provider = "{SOURCE_PROVIDER}"
approval_policy = "never"
sandbox_mode = "read-only"
[model_providers.{SOURCE_PROVIDER}]
name = "Isolated 429 source"
base_url = "{source_url}"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
experimental_bearer_token = "{source_token}"
[model_providers.{FALLBACK_PROVIDER}]
name = "Isolated OmniRoute endpoint"
base_url = "{fallback_url}"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
experimental_bearer_token = "{fallback_token}"
''')
    native_config_hash = digest(native_config)
    # A fresh fixture daemon exposes the durable failed thread as a cold
    # resume. The recovery and owner restart below share one daemon.
    endpoint, alias = root / "codex.sock", root / "control.sock"
    alias.symlink_to(endpoint.name)
    with codex_server(codex, endpoint, env, project):
        with native_client(alias, home) as (seed, wait_for_turn):
            thread, failure_id = seed_failure(seed, wait_for_turn, project, source)

    data = make_owner_profile(root, codex, home, project, alias)
    database = Path(data["database"])
    binding = data["owner"]
    profile = root / "owner.json"
    private_write(profile, json.dumps(data))
    wrong_backup, exact_backup = root / "wrong-account.sqlite", root / "exact-account.sqlite"
    quota_backup(wrong_backup, fallback_token, OTHER_ACCOUNT)
    quota_backup(exact_backup, fallback_token, ACCOUNT)
    backup_hashes = [digest(wrong_backup), digest(exact_backup)]
    private_write(root / "session-autostart.json", json.dumps({
        "version": 8, "enabled": True, "recoverOnFailure": True, "recoverOnDisconnect": False,
        "waitForQuota": True, "fallbackForQuota": True, "sessions": [],
    }))

    with codex_server(codex, endpoint, env, project) as daemon, native_client(alias, home) as (read, _):
        failed = turns(read, thread)
        require(len(failed) == 1 and failed[0]["id"] == failure_id and failed[0]["status"] == "failed",
                "original terminal turn did not survive the fixture daemon restart")
        cold = read("thread/read", {"threadId": thread, "includeTurns": False})["thread"]
        require(cold["id"] == thread and cold["status"]["type"] == "notLoaded"
                and cold["modelProvider"] == SOURCE_PROVIDER and cold["model"] == SOURCE_MODEL,
                "cold thread did not retain the original provider and model")
        with owner_client(owner, profile, env) as provision:
            proxy_count = attest_proxies(provision, codex, endpoint)
            registration = session_tool(provision, action="register", instance_ref=INSTANCE,
                                        native_session_id=thread, request_key="fixture-register")
        require(registration["address"]["native_session_id"] == thread, "wrong registered native thread")
        ref = registration["session_ref"]

        route = {"workspace": str(project), "provider": FALLBACK_PROVIDER, "model": FALLBACK_MODEL,
                 "omniroute": {"endpoint": fallback_url, "database": str(wrong_backup),
                               "account": ACCOUNT, "upstream_provider": "codex"}}
        binding["codex_recovery"] = {"autopilot_state_dir": str(root), "fallback_routes": [route]}
        private_write(profile, json.dumps(data))
        with owner_client(owner, profile, env):
            time.sleep(3)  # The owner automation's initial tick runs immediately, then every two seconds.
        require(fallback.count == 0,
                "the backup with quota on a different account admitted fallback")

        if isinstance(source.expected_error, dict):
            # Both the original route's backoff and the verified cold alternate
            # must be eligible when the next owner chooses between them.
            time.sleep(max(0, failed[0]["completedAt"] + 31 - time.time()))
        route["omniroute"]["database"] = str(exact_backup)
        private_write(profile, json.dumps(data))
        with owner_client(owner, profile, env) as active:
            require(attest_proxies(active, codex, endpoint) == proxy_count, "lost shared proxy identity")

            def completed():
                staged = staged_rows(database, thread)
                require(not any(state == "unknown" for _, state, _ in staged), "delivery became unknown")
                confirmed = [(key, json.loads(receipt)) for key, state, receipt in staged
                             if state == "confirmed" and receipt]
                native_turns = turns(read, thread)
                if len(confirmed) != 2 or len(native_turns) != 3 or native_turns[-1]["status"] != "completed":
                    return None
                for stage, turn in zip(("primary", "fallback"), native_turns[1:]):
                    matching = [(key, receipt) for key, receipt in confirmed
                                if re.fullmatch(r"codex-recovery:[0-9a-f]{64}:" + stage + r"(?::[0-9]+)?", key)]
                    require(len(matching) == 1 and matching[0][1]["native_id"] == turn["id"],
                            f"{stage} receipt or request key did not match exact turn")
                    user_items = [item for item in turn.get("items", []) if item.get("type") == "userMessage"]
                    require(len(user_items) == 1 and user_items[0].get("clientId") == matching[0][0],
                            f"{stage} key did not match the delivered native input")
                return staged

            try:
                # The owner scans every 30s. Release of its native subscription
                # can span two scans. The fallback follows two minutes after the primary.
                rows = wait_for("staged primary and cold fallback did not complete", completed, seconds=285)
            except TimeoutError as error:
                states = [(key, state) for key, state, _ in staged_rows(database, thread)]
                outcomes = [turn["status"] for turn in turns(read, thread)]
                rejected = [json.loads(result).get("reason") for sid, state, _, result in receipt_rows(database)
                            if sid == thread and state == "rejected" and result]
                status = read("thread/read", {"threadId": thread, "includeTurns": False})["thread"]["status"]
                raise RuntimeError(f"{error}; states={states}, native turns={outcomes}, thread status={status}, "
                                   f"source requests={source.count}, fallback requests={fallback.count}, "
                                   f"rejected before submission={rejected}") from error
            recovery_id = checked_transcript(read, thread, failure_id)
            live = read("thread/read", {"threadId": thread, "includeTurns": False})["thread"]
            require(live["id"] == thread and live["modelProvider"] == SOURCE_PROVIDER
                    and live["model"] == FALLBACK_MODEL,
                    "recovery did not keep the pinned provider ID and select the alternate model")
            require(any(state == "confirmed" and json.loads(receipt)["native_id"] == recovery_id
                        for _, state, receipt in rows if receipt), "fallback receipt mismatch")
            wait_for_transcript_answer(active, ref, answer, "fallback reply unavailable in the owner transcript")

        with owner_client(owner, profile, env) as restarted:
            require(attest_proxies(restarted, codex, endpoint) == proxy_count, "restarted owner lost proxy identity")
            time.sleep(3)
            wait_for_transcript_answer(restarted, ref, answer, "restarted owner lost the fallback reply")
            require(daemon.poll() is None and checked_transcript(read, thread, failure_id) == recovery_id,
                    "shared server or native recovery turn changed during owner restart")
        require(staged_rows(database, thread) == rows, "owner restarted with changed recovery receipts")
        require(source.count == 2 and fallback.count == 1 and fallback.accepted == [FALLBACK_MODEL],
                "provider request counts changed or fallback did not use the authorized model")
        require([digest(wrong_backup), digest(exact_backup)] == backup_hashes,
                "quota backup contents changed")
        require(digest(native_config) == native_config_hash, "native Codex profile changed")
        return {"result": "PASS", "thread": thread, "failed_turn": failure_id,
                "recovery_turn": recovery_id, "source_http_status": 429, "source_requests": 2,
                "fallback_requests": 1, "fallback_model": FALLBACK_MODEL,
                "pinned_provider_id": SOURCE_PROVIDER, "exact_fallback_authorization": True,
                "fixture_account": ACCOUNT, "native_profile_unchanged": True,
                "other_account_blocked": True, "receipt_state": "confirmed", "proxy_children": proxy_count,
                "owner_restart_repeat": 0, "sqlite_backups_unchanged": True}


def exercise_crash(root, codex, owner, source, fallback, answer):
    home, project = root / "codex-home", root / "project"
    endpoint, alias = root / "codex.sock", root / "control.sock"
    env = {"HOME": str(home), "CODEX_HOME": str(home), "PATH": "/usr/bin:/bin"}
    original_prompt = "Continue after an isolated server crash. Reply without using tools."
    profile = root / "owner.json"
    enabled = json.loads(profile.read_text())
    database = Path(enabled["database"])
    settings_path = root / "session-autostart.json"
    settings = json.loads(settings_path.read_text())
    settings["recoverOnDisconnect"] = True
    private_write(settings_path, json.dumps(settings))
    activation = root / "activate-crash-recovery.json"
    handoff = {"activation_file": str(activation)}
    for name, field in (("human_stops", "sessions"), ("human_requests", "requests"),
                        ("choices", "requests"), ("unfinished_sessions", "sessions")):
        registry = root / f"{name}.json"
        private_write(registry, json.dumps({"version": 1, field: []}))
        handoff[name] = str(registry)

    with ExitStack() as running_owner:
        with codex_server(codex, endpoint, env, project) as daemon, native_client(alias, home) as (seed, _):
            thread = seed("thread/start", {"cwd": str(project), "model": CRASH_MODEL})["thread"]["id"]
            interrupted = seed("turn/start", {"threadId": thread, "input": [
                {"type": "text", "text": original_prompt},
            ]})["turn"]["id"]
            require(source.crash_entered.wait(10), "the original request did not reach the fixture model")
            handoff["native_sessions"] = [thread]
            enabled["owner"]["codex_recovery"]["legacy_handoff"] = handoff
            private_write(profile, json.dumps(enabled))
            active = running_owner.enter_context(owner_client(owner, profile, env))
            registered = session_tool(active, action="register", instance_ref=INSTANCE,
                                      native_session_id=thread, request_key="crash-fixture-register")
            ref = registered["session_ref"]
            daemon.kill()
            daemon.wait(timeout=5)
            source.crash_release.set()
        endpoint.unlink(missing_ok=True)
        with codex_server(codex, endpoint, env, project), native_client(alias, home) as (read, _):
            receipt = verify_crash(read, active, database, thread, interrupted, ref,
                                   original_prompt, answer, activation)
            running_owner.close()
            with owner_client(owner, profile, env) as reopened:
                time.sleep(3)
                require(crash_receipt(read, database, thread) == receipt
                        and answer in json.dumps(session_tool(reopened, action="messages", session_ref=ref)),
                        "crash recovery evidence changed on owner restart")
    require(source.crash_requests == 2 and fallback.count == 1,
            "crash recovery repeated a request or changed provider")
    return {"crash_requests": source.crash_requests, "crash_owner_restart_repeat": 0,
            "crash_owner_survived_app_server_restart": True,
            "crash_original_turn": interrupted, "crash_recovery_turn": receipt["native_id"]}


def crash_receipt(read, database, thread):
    rows = [row for row in receipt_rows(database) if row[0] == thread]
    if rows and rows[0][1] == "rejected":
        diagnose_rejection(read, thread, rows[0])
    if len(rows) != 1 or rows[0][1] != "confirmed":
        return None
    packet = turns(read, thread)
    if len(packet) != 2 or packet[1]["status"] != "completed":
        return None
    receipt = json.loads(rows[0][2])
    require(receipt["address"]["native_session_id"] == thread
            and receipt["native_id"] == packet[1]["id"], "crash receipt does not match")
    return receipt


def verify_crash(read, active, database, thread, interrupted, ref, original_prompt, answer, activation):
    before = turns(read, thread)
    require(len(before) == 1 and before[0]["id"] == interrupted
            and before[0]["completedAt"] is None and before[0]["status"] == "interrupted"
            and original_prompt in json.dumps(before[0]),
            "the restarted server did not expose the original interrupted turn")
    require(not any(row[0] == thread for row in receipt_rows(database)),
            "recovery dispatch preceded the ownership handoff")
    private_write(activation, "true\n")
    began = time.monotonic()
    deadline = began + 90
    observed_states = None

    def observe_admission():
        nonlocal observed_states
        rows = staged_rows(database, thread)
        states = [(key, state) for key, state, _ in rows]
        if states != observed_states:
            print(json.dumps({"phase": "crash_admission_state",
                              "elapsed_seconds": round(time.monotonic() - began, 3),
                              "states": states}), flush=True)
            observed_states = states
        if any(state == "rejected" for _, state, _ in rows):
            rejected = next(row for row in receipt_rows(database)
                            if row[0] == thread and row[1] == "rejected")
            diagnose_rejection(read, thread, rejected)
        if len(rows) != 1 or rows[0][1] not in ("admitted", "confirmed"):
            return None
        key, _, raw = rows[0]
        require(raw is not None, "crash admission has no durable receipt")
        receipt = json.loads(raw)
        require(receipt["address"]["native_session_id"] == thread
                and receipt["request_key"] == key
                and receipt["native_id"] != interrupted,
                "crash admission receipt does not bind the recovery turn")
        return key, receipt

    def describe_readback():
        packet = turns(read, thread)
        staged = staged_rows(database, thread)
        summary = []
        for key, state, raw in staged:
            saved = json.loads(raw) if raw else {}
            summary.append({"state": state, "key": key, "native_id": saved.get("native_id")})
        return {"elapsed_seconds": round(time.monotonic() - began, 3),
                "intents": summary,
                "native_turns": [{"id": turn["id"], "status": turn["status"],
                                  "started_at": turn.get("startedAt"),
                                  "completed_at": turn.get("completedAt"),
                                  "user_items": [{"id": item.get("id"), "key": item.get("clientId")}
                                                 for item in turn.get("items", [])
                                                 if item.get("type") == "userMessage"]}
                                 for turn in packet]}

    phase = "admission"
    try:
        key, admitted = wait_for("Codex did not durably admit the crash recovery turn",
                                 observe_admission, seconds=max(0, deadline - time.monotonic()))
        print(json.dumps({"phase": "crash_admitted",
                          "elapsed_seconds": round(time.monotonic() - began, 3),
                          "key": key, "native_id": admitted["native_id"]}), flush=True)
        phase = "confirmation"
        # Preserve the original end-to-end watchdog. Distinguish a delayed
        # submission from a lost readback without granting either extra time.
        receipt = wait_for("Codex did not reconcile the crash turn with the same owner",
                           lambda: crash_receipt(read, database, thread),
                           seconds=max(0, deadline - time.monotonic()))
        require(receipt == admitted, "crash confirmation changed the durable receipt")
        print(json.dumps({"phase": "crash_confirmed", **describe_readback()}), flush=True)
    except TimeoutError as error:
        try:
            print(json.dumps({"phase": "crash_timeout", "waiting_for": phase,
                              **describe_readback()}), flush=True)
        except Exception as diagnostic_error:
            print(json.dumps({"phase": "crash_diagnostic_failed",
                              "error": str(diagnostic_error)}), flush=True)
        raise RuntimeError(f"{error}; phase={phase}") from error
    require(turns(read, thread)[0] == before[0], "crash recovery replaced the original input")
    require(answer in json.dumps(session_tool(active, action="messages", session_ref=ref)),
            "Codex owner cannot read back the crash recovery answer")
    return receipt


def verify_independent_followup(read, wait_for_turn, owner, profile, env, database, session, requests, activation):
    thread, _, ref = session
    prior = turns(read, thread)
    old_recovery = prior[-1]["id"]
    prior_rows = [row for row in receipt_rows(database) if row[0] == thread]
    old_row, = [row for row in prior_rows
                 if row[2] and json.loads(row[2])["native_id"] == old_recovery]
    prior_request_count = len(requests)
    require(old_row[1] == "confirmed" and json.loads(old_row[2])["native_id"] == old_recovery,
            "follow-up needs the exact receipt of the failed recovery")
    client_id = "independent-native-user-input"
    user_turn = read("turn/start", {"threadId": thread, "turnTrigger": "composer",
                                    "clientUserMessageId": client_id, "input": [
        {"type": "text", "text": "This is a new request. Reply with one word."},
    ]})["turn"]["id"]
    failed = wait_for_turn(thread, user_turn)
    history = turns(read, thread)
    user_items = [item for item in history[-1]["items"] if item["type"] == "userMessage"]
    require(len(history) == len(prior) + 1 and history[:-1] == prior and history[-1]["id"] == user_turn
            and len({turn["id"] for turn in history}) == len(prior) + 1
            and len(requests) == prior_request_count + 1
            and failed["status"] == "failed"
            and failed["error"]["codexErrorInfo"] == {"responseTooManyFailedAttempts": {"httpStatusCode": 429}}
            and len(user_items) == 1 and user_items[0].get("clientId") == client_id,
            "independent user 429 was not the latest native turn")
    boundary = ["codex-recovery-v1", json.loads(old_row[2])["address"], user_turn, user_items[0]["id"]]
    new_key = "codex-recovery:" + hashlib.sha256(json.dumps(boundary, separators=(",", ":")).encode()).hexdigest() + ":primary"
    print(json.dumps({"phase": "independent_user_429", "old_recovery": old_recovery,
                      "old_receipt_state": old_row[1], "latest_user_turn": user_turn}), flush=True)
    data = json.loads(profile.read_text())
    data["owner"]["codex_recovery"]["runner"] = "service"
    private_write(profile, json.dumps(data))
    before = receipt_rows(database)
    with owner_client(owner, profile, env) as client:
        session_tool(client, action="messages", session_ref=ref)
        # The same failed input will be eligible for the service after this window.
        # Leave the MCP path open through a scan and the 429 cooldown.
        time.sleep(max(0, failed["completedAt"] + 40 - time.time()))
        require(len(requests) == prior_request_count + 1
                and receipt_rows(database) == before and turns(read, thread) == history,
                "MCP scheduled recovery for a service-owned profile")
    private_write(activation, "false")
    with recovery_service(owner, profile, env) as active:
        lock = Path(env["CODEX_HOME"]) / ".agent-herder-codex-recovery.lock"

        def locked():
            require(active.poll() is None, "Codex recovery service exited with stdin closed")
            try:
                with lock.open("rb") as guard:
                    fcntl.flock(guard, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return True
            except FileNotFoundError:
                pass
            return False

        wait_for("recovery service did not take its home lock", locked, seconds=8)
        duplicate = subprocess.run(
            [str(owner), "--run-codex-recovery", str(profile)], env=env,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=8,
        )
        require(duplicate.returncode != 0 and b"Codex recovery service is already running" in duplicate.stderr,
                f"could not verify exclusive recovery ownership: {duplicate.stderr.decode(errors='replace')}")
        private_write(activation, "true")

        def posted():
            require(active.poll() is None, "Codex recovery service exited with stdin closed")
            return len(requests) >= prior_request_count + 2

        try:
            wait_for("independent user turn remained blocked", posted, seconds=68)
        except TimeoutError as error:
            states = [row[1] for row in receipt_rows(database) if row[0] == thread]
            raise RuntimeError(f"{error}; native_turns={len(turns(read, thread))}, "
                               f"http_requests={len(requests)}, receipt_states={states}") from error
        wait_for("independent recovery did not complete", lambda: len(now := turns(read, thread)) == len(history) + 1
                 and now[-1]["status"] == "completed")
        now = turns(read, thread)
        require(now[:-1] == history and now[-1]["id"] not in {t["id"] for t in history}
                and len(requests) == prior_request_count + 2
                and requests[-1] - requests[-2] >= 29
                and any(item.get("clientId") == new_key and item["type"] == "userMessage"
                        for item in now[-1]["items"]),
                "owner replayed or replaced an earlier turn, or bypassed the follow-up cooldown")
        new_recovery = now[-1]["id"]

        def exact_followup_receipts():
            rows = [row for row in receipt_rows(database) if row[0] == thread]
            confirmed = [json.loads(row[2]) for row in rows if row[1] == "confirmed" and row[2]]
            return (len(rows) == len(confirmed) == len(prior_rows) + 1
                    and any(row[2] == old_row[2] for row in rows)
                    and any(r["native_id"] == new_recovery and r["request_key"] == new_key for r in confirmed))

        wait_for("missing durable receipts for the two distinct recoveries", exact_followup_receipts, seconds=45)
        admitted = receipt_rows(database)
    with recovery_service(owner, profile, env):
        time.sleep(34)
        require(receipt_rows(database) == admitted and len(requests) == prior_request_count + 2
                and turns(read, thread) == now,
                "recovery service replayed a native turn after restart")
    return {"old_recovery_turn": old_recovery, "user_turn": user_turn, "new_recovery_turn": new_recovery,
            "old_admission": "confirmed", "old_turn_status": history[1]["status"],
            "http_requests": len(requests), "new_receipt": "confirmed",
            "cooldown_seconds": round(requests[-1] - requests[-2], 1),
            "without_mcp_client": True, "mcp_recovery_deliveries": 0, "default_service_start_rejected": True,
            "duplicate_service_rejected": True, "service_restart_repeat": 0}


def exercise_same_route_429(root, codex, owner, module, token, quota_profile):
    home, project = root / "codex-home", root / "project"
    home.mkdir(mode=0o700)
    project.mkdir(mode=0o700)
    env = {"HOME": str(home), "CODEX_HOME": str(home), "PATH": "/usr/bin:/bin"}
    endpoint = root / "codex.sock"
    profile = root / "owner.json"
    data = make_owner_profile(root, codex, home, project, endpoint)
    database = Path(data["database"])
    private_write(profile, json.dumps(data))
    private_write(root / "session-autostart.json", json.dumps({
        "version": 8, "enabled": True, "sessions": [], "recoverOnFailure": True,
    }))
    warm, cold, held = "warm-model", "cold-model", "human-stop-model"
    observed = "legacy-interruption-model"
    blocked = "preexisting-blocked-goal-model"
    cold_provider = "fixture-secondary-responses"
    cold_token = "fixture-secondary-" + secrets.token_hex(24)
    persistent = FALLBACK_MODEL if quota_profile else "persistent-model"
    recoverable_models = (warm, cold, persistent, blocked, observed)
    requests = {model: [] for model in (*recoverable_models, held)}
    warm_requested = threading.Event()
    warm_may_fail = threading.Event()

    def provider_for(model):
        return cold_provider if model == cold else SOURCE_PROVIDER

    class Provider(module.Handler):
        def send_responses(self, request, sequence):
            model = request.get("model")
            expected_token = cold_token if model == cold else token
            require(model in requests and self.headers.get("Authorization") == f"Bearer {expected_token}",
                    "unexpected recovery model or credential")
            requests[model].append(time.monotonic())
            if model == warm and len(requests[model]) == 1:
                warm_requested.set()
                require(warm_may_fail.wait(15), "fixture goal was not set before the fake 429")
            if (model == persistent
                    and "This is a new request." in json.dumps(request)
                    and len(requests[model]) == 4):
                return self.reply(429, "application/json", b'{"error":{"message":"Too many requests"}}')
            failures = 2 if model == persistent else 1
            if len(requests[model]) > failures:
                return super().send_responses(request, sequence)
            return self.reply(429, "application/json", b'{"error":{"message":"Too many requests"}}')

    with ExitStack() as stack:
        url = stack.enter_context(http_fixture(Provider))
        private_write(home / "config.toml", f'''
model_provider = "opencodex"
model = "unused-default-model"
approval_policy = "never"
sandbox_mode = "read-only"
[model_providers.opencodex]
name = "Isolated opencodex"
base_url = "{url}"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
experimental_bearer_token = "{token}"
[model_providers.{cold_provider}]
name = "Isolated secondary Responses provider"
base_url = "{url}"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
experimental_bearer_token = "{cold_token}"
''')
        config_hash = digest(home / "config.toml")
        def seed(call, wait, model):
            provider = provider_for(model)
            thread = call("thread/start", {"cwd": str(project), "model": model, "modelProvider": provider})["thread"]["id"]
            if model == blocked:
                goal = call("thread/goal/set", {"threadId": thread, "status": "blocked",
                                                 "objective": "Independent existing fixture goal."})["goal"]
                require(goal["status"] == "blocked", "fixture did not establish a pre-existing blocked goal")
                # Codex timestamps have second precision. Distinguish this goal from a
                # goal created and blocked by the failing composer turn itself.
                wait_for("fixture goal timestamp did not advance",
                         lambda: int(time.time()) > goal["createdAt"], seconds=3)
            turn = call("turn/start", {"threadId": thread, "turnTrigger": "composer", "input": [
                {"type": "text", "text": "Reply with one word without using tools."},
            ]})["turn"]["id"]
            if model == warm:
                try:
                    require(warm_requested.wait(10), "composer turn did not reach the fake model")
                    for _ in range(2):  # Codex answers before the turn takes the goal; the second set waits for the first.
                        goal = call("thread/goal/set", {"threadId": thread, "status": "active", "objective": "Finish the existing fixture response."})["goal"]
                        require(goal["status"] == "active", "the composer turn did not acquire an active goal")
                    active_goal = goal
                finally:
                    warm_may_fail.set()
            failed = wait(thread, turn)
            message = "exceeded retry limit, last status: 429 Too Many Requests"
            require(failed["status"] == "failed" and message in failed["error"]["message"]
                    and failed["error"]["codexErrorInfo"] == {"responseTooManyFailedAttempts": {"httpStatusCode": 429}},
                    f"unexpected native failure: {failed['error']}")
            if model == warm:
                goal = call("thread/goal/get", {"threadId": thread})["goal"]
                require(goal_blocked_by_failed_turn(thread, turn, active_goal, goal, failed),
                        f"the fake 429 did not block the goal during the composer turn: goal={goal!r}, completedAt={failed['completedAt']!r}")
            if model == blocked:
                goal = call("thread/goal/get", {"threadId": thread})["goal"]
                require(goal["status"] == "blocked" and goal["createdAt"] < failed["startedAt"],
                        "expected a blocked goal that predated the failed turn")
            print(json.dumps({"phase": "seeded", "provider": provider, "model": model,
                              "failure": message}), flush=True)
            return thread, turn

        with codex_server(codex, endpoint, env, project), native_client(endpoint, home) as (call, wait):
            cold_seed = seed(call, wait, cold)
        stack.enter_context(codex_server(codex, endpoint, env, project))
        read, wait_for_turn = stack.enter_context(native_client(endpoint, home))
        sessions = {}
        with owner_client(owner, profile, env) as provision:
            for model in recoverable_models:
                thread, turn = cold_seed if model == cold else seed(read, wait_for_turn, model)
                native_thread = read("thread/read", {"threadId": thread, "includeTurns": False})["thread"]
                statuses = ("notLoaded",) if model == cold else ("idle", "systemError")
                require(native_thread["modelProvider"] == provider_for(model) and native_thread["model"] == model
                        and native_thread["status"]["type"] in statuses, "original route or load state changed")
                ref = session_tool(provision, action="register", instance_ref=INSTANCE,
                                   native_session_id=thread, request_key=f"register-{model}")["session_ref"]
                sessions[model] = (thread, turn, ref)
                print(json.dumps({"phase": "registered", "model": model, "status": native_thread["status"]["type"]}),
                      flush=True)
            held_thread, held_turn = seed(read, wait_for_turn, held)
            held_ref = session_tool(provision, action="register", instance_ref=INSTANCE,
                                    native_session_id=held_thread, request_key="register-human-stop")["session_ref"]
            stop = provision.request("tools/call", {
                "_meta": MCP_META, "name": "session_stop",
                "arguments": {"session_ref": held_ref, "request_key": "fixture-human-stop"},
            })
            require(not stop.get("isError") and stop["structuredContent"]["hold"] == "active",
                    "the owner did not record HumanStop for the fixture chat")

        activation, stops, questions, choices, unfinished = (root / name for name in (
            "recovery-enabled.json", "human-stops.json", "human-requests.json", "choices.json",
            "unfinished-sessions.json"))
        private_write(activation, "true")
        private_write(stops, json.dumps({"version": 1, "sessions": [{
            "harness": "codex", "id": sessions[warm][0], "active": True,
            "stop": {"id": "older-native-turn", "turnId": "older-native-turn", "reason": "interrupted",
                     "at": "2000-01-01T00:00:00Z"},
        }, {
            "harness": "codex", "id": sessions[observed][0], "active": True,
            "stop": {"id": "unattributed", "reason": "unrecognized"},
        }]}))
        stops_hash = digest(stops)
        for path in (questions, choices):
            private_write(path, json.dumps({"version": 1, "requests": []}))
        private_write(unfinished, json.dumps({"version": 1, "sessions": []}))
        data["owner"]["codex_recovery"] = {
            "autopilot_state_dir": str(root),
            "legacy_handoff": {
                "native_sessions": [session[0] for session in sessions.values()] + [held_thread],
                "activation_file": str(activation), "human_stops": str(stops), "human_requests": str(questions),
                "choices": str(choices), "unfinished_sessions": str(unfinished),
            },
        }
        protected = {
            "human_stop": (held, held_thread, held_turn, "human_stop_active"),
        }

        def check_holds(client):
            for _, thread, _, reason in protected.values():
                def read_status():
                    result = client.request("tools/call", {"_meta": MCP_META, "name": "automation_wait_status", "arguments": {
                        "harness": "codex", "native_session_id": thread,
                        "node_ref": "fixture-node",
                    }})
                    status = result["structuredContent"]
                    if result.get("isError") and status.get("code") in (
                            "scope_unavailable", "legacy_migration_unavailable"):
                        # The status reader and the recovery tick share the authority lock.
                        return False
                    require(not result.get("isError"), f"wait_status failed: {status}")
                    return status

                status = wait_for(f"could not read recovery hold for {reason}", read_status, seconds=5)
                require(status["blocked"] and status["reason"] == reason,
                        f"incorrect recovery hold for {reason}: {status}")

        if quota_profile:
            backup = root / "primary-quota.sqlite"
            quota_backup(backup, token, ACCOUNT)
            data["owner"]["codex_recovery"]["fallback_routes"] = [{
                "workspace": str(project), "provider": "opencodex", "model": persistent,
                "omniroute": {"endpoint": url, "database": str(backup), "account": ACCOUNT, "upstream_provider": "codex"},
            }]
            private_write(root / "codex-quota-guard.json", json.dumps({
                "version": 1, "policy": {"enabled": True, "minRemainingPercent": 20, "onUnknown": "allow"},
            }))
        private_write(profile, json.dumps(data))
        private_write(activation, "false")
        try:
            service = subprocess.run(
                [str(owner), "--run-codex-recovery", str(profile)], env=env,
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=6,
            )
        except subprocess.TimeoutExpired as error:
            raise RuntimeError("standalone recovery accepted a profile assigned to MCP") from error
        require(service.returncode != 0 and b"codex_recovery.runner=service" in service.stderr,
                f"unexpected service profile refusal: {service.stderr.decode(errors='replace')}")
        private_write(activation, "true")
        with owner_client(owner, profile, env) as active:
            check_holds(active)
            time.sleep(3)  # The initial owner scan runs immediately.
            early = {model: len(seen) for model, seen in requests.items()}
            require(all(n == 1 for n in early.values()) and not receipt_rows(database),
                    f"recovery admitted before cooldown; HTTP requests={early}, receipts={len(receipt_rows(database))}")
            expected_requests = {model: (3 if model == persistent else 2)
                                 for model in recoverable_models}
            try:
                wait_for("missing same-route recovery", lambda: all(
                    len(requests[m]) >= expected_requests[m] for m in recoverable_models), seconds=240)
            except TimeoutError as error:
                counts = {model: len(seen) for model, seen in requests.items()}
                raise RuntimeError(f"{error}; HTTP requests={counts}, receipts={len(receipt_rows(database))}") from error
            for model, (thread, original, ref) in sessions.items():
                expected_turns = expected_requests[model]
                wait_for("recovery did not settle", lambda: len(t := turns(read, thread)) == expected_turns
                         and t[-1]["status"] == "completed")
                current = turns(read, thread)
                require(len(current) == expected_turns and current[0]["id"] == original,
                        "original turn changed or same-route retries did not finish")
                result = read("thread/read", {"threadId": thread, "includeTurns": False})["thread"]
                require(result["modelProvider"] == provider_for(model) and result["model"] == model,
                        "resumed thread changed provider or model")
                wait_for_transcript_answer(active, ref, module.ANSWER,
                                           "owner could not read back the recovered answer")
                require(requests[model][1] - requests[model][0] >= 29, "owner immediately replayed a 429")

            def exact_receipts():
                rows = receipt_rows(database)
                if ({row[0] for row in rows} != {s[0] for s in sessions.values()}
                        or len(rows) != sum(expected_requests.values()) - len(sessions)):
                    return False
                for model, (thread, _, _) in sessions.items():
                    expected_ids = {turn["id"] for turn in turns(read, thread)[1:]}
                    thread_rows = [row for row in rows if row[0] == thread]
                    if (len(thread_rows) != expected_requests[model] - 1
                            or {json.loads(row[2])["native_id"] for row in thread_rows if row[2]} != expected_ids):
                        return False
                for thread, state, receipt, _ in rows:
                    # Confirm the delivery even when its native model turn failed.
                    if state != "confirmed" or not receipt:
                        return False
                    admitted = json.loads(receipt)
                    if (admitted["address"]["native_session_id"] != thread
                            or admitted["native_id"] not in {turn["id"] for turn in turns(read, thread)[1:]}):
                        return False
                return True

            try:
                wait_for("durable receipt did not match the exact native turn and outcome", exact_receipts, seconds=45)
            except TimeoutError as error:
                raise RuntimeError(
                    f"{error}; requests={{{model: len(seen) for model, seen in requests.items()}}}; "
                    f"receipts={receipt_rows(database)}; turns={{{model: len(turns(read, thread)) for model, (thread, _, _) in sessions.items()}}}"
                ) from error
        receipts = receipt_rows(database)
        with owner_client(owner, profile, env) as restarted:
            time.sleep(34)  # Let the restarted owner recheck the settled recovery across two scans.
            check_holds(restarted)
        require(receipt_rows(database) == receipts
                and all(len(requests[m]) == expected_requests[m] for m in recoverable_models)
                and all(len(turns(read, thread)) == expected_requests[model]
                        for model, (thread, _, _) in sessions.items()),
                "owner delivered another continuation after the first recovery")
        for model, thread, failed_turn, reason in protected.values():
            history = turns(read, thread)
            require(len(requests[model]) == 1 and len(history) == 1
                    and history[0]["id"] == failed_turn and history[0]["status"] == "failed",
                    f"the owner recovered a protected chat: {reason}")
        require(digest(home / "config.toml") == config_hash, "native profile changed")
        require(digest(stops) == stops_hash, "the historical stop record was modified")
        proof = {
            "provider": "opencodex", "alternate_routes": 0,
            "quota_state": "positive" if quota_profile else "unknown",
            "positive_quota_model": persistent if quota_profile else None,
            "receipts": {m: next(r[1] for r in receipts if r[0] == s[0]) for m, s in sessions.items()},
            "outcomes": {m: turns(read, s[0])[-1]["status"] for m, s in sessions.items()},
            "http_requests": {model: len(seen) for model, seen in requests.items()},
            "recheck_seconds": {model: round(requests[model][1] - requests[model][0], 1)
                                for model in recoverable_models},
            "same_chat": {"thread": sessions[warm][0], "historical_abort_turn": "older-native-turn",
                          "failed_turn": sessions[warm][1],
                          "recovery_turn": turns(read, sessions[warm][0])[-1]["id"], "model": warm},
            "secondary_route": {"thread": sessions[cold][0], "failed_turn": sessions[cold][1],
                                "recovery_turn": turns(read, sessions[cold][0])[-1]["id"],
                                "provider": cold_provider, "model": cold},
            "preexisting_goal": {
                "status_after_recovery": read("thread/goal/get", {"threadId": sessions[blocked][0]})["goal"]["status"],
                "thread": sessions[blocked][0], "failed_turn": sessions[blocked][1],
                "recovery_turn": turns(read, sessions[blocked][0])[-1]["id"], "model": blocked,
            },
            "owner_restart_repeat": 0,
        }
        require(proof["preexisting_goal"]["status_after_recovery"] == "blocked",
                "technical recovery rearmed the goal")
        proof.update({case: {"thread": thread, "failed_turn": turn, "reason": reason, "recovery_requests": 0}
                      for case, (_, thread, turn, reason) in protected.items()})
        proof["independent_followup"] = verify_independent_followup(
            read, wait_for_turn, owner, profile, env, database, sessions[persistent], requests[persistent], activation)
        require(all(len(requests[model]) == 1 for model, _, _, _ in protected.values()),
                "recovery service sent input to a protected chat")
        return proof


def inside(parent_namespace, same_route_only=False, quota_profile=False):
    require(namespace() != parent_namespace and {name for _, name in socket.if_nameindex()} == {"lo"},
            "isolated loopback-only network required")
    root = Path("/stand")
    require(root.is_mount() and root.stat().st_uid == os.geteuid(), "private fixture mount required")
    root.chmod(0o700)
    os.umask(0o077)
    # Keep the exact installed bytes in a private executable. The profile
    # rejects group-writable launcher paths, including read-only bind mounts.
    codex = root / "codex"
    installed = Path("/fixture/codex")
    shutil.copyfile(installed, codex)
    codex.chmod(0o500)
    require(digest(codex) == digest(installed), "isolated Codex binary copy differs from installed bytes")
    owner = Path("/fixture/owner")
    source_token = "fixture-source-" + secrets.token_hex(24)
    fallback_token = "fixture-fallback-" + secrets.token_hex(24)
    module = model_fixture()
    if same_route_only:
        proof = exercise_same_route_429(root, codex, owner, module, source_token, quota_profile)
        print(json.dumps(dict(proof, result="PASS", network="loopback-only", owner_sha256=digest(owner))), flush=True)
        return
    source, fallback = model_providers(source_token, fallback_token, module, throttled=True)
    with http_fixture(source) as primary_url, http_fixture(fallback) as fallback_url:
        proof = exercise(root, codex, owner, primary_url, fallback_url, source,
                         fallback, module.ANSWER, source_token, fallback_token)
        proof.update(exercise_crash(root, codex, owner, source, fallback, module.ANSWER))
    class Success(module.Handler):
        pass
    with http_fixture(Success) as success_url:
        proof.update(exercise_full_create(root / "required-create", codex, owner, success_url, module.ANSWER))
    proof.update({"codex_sha256": digest(codex), "owner_sha256": digest(owner), "network": "loopback-only"})
    print(json.dumps(proof, sort_keys=True), flush=True)


def main(script=__file__, description=__doc__):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--codex", type=Path, required=True)
    parser.add_argument("--owner", type=Path, required=True)
    parser.add_argument("--same-route-429", action="store_true",
                        help="exercise a connected custom provider with no alternate route")
    parser.add_argument("--same-route-quota", action="store_true",
                        help="exercise same-route cooldown with unknown-allow and positive bound quota")
    args = parser.parse_args()
    codex, owner = (path.resolve(strict=True) for path in (args.codex, args.owner))
    for executable in (codex, owner):
        require(stat.S_ISREG(executable.stat().st_mode) and os.access(executable, os.X_OK),
                f"expected an executable regular file: {executable}")
        with executable.open("rb") as stream:
            require(stream.read(4) == b"\x7fELF", f"expected a native ELF binary: {executable}")
    bwrap = shutil.which("bwrap")
    require(bwrap, "Bubblewrap required")
    tests = Path(__file__).resolve().parent
    store = tests.parents[1] / "crates/herder/src/store"
    command = [
        bwrap, "--unshare-user", "--uid", "0", "--gid", "0", "--unshare-net", "--unshare-pid",
        "--die-with-parent", "--new-session", "--clearenv", "--setenv", "PATH", "/usr/bin:/bin",
        "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
        "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib64", "/lib64", "--proc", "/proc",
        "--dev", "/dev", "--tmpfs", "/tmp", "--tmpfs", "/stand", "--chdir", "/stand",
        "--ro-bind", str(tests), "/fixture/native", "--ro-bind", str(store), "/fixture/store",
        "--ro-bind", str(codex), "/fixture/codex", "--ro-bind", str(owner), "/fixture/owner",
        "--", "/usr/bin/python3", "-uB", f"/fixture/native/{Path(script).name}", "--inside", namespace(),
    ]
    if args.same_route_429 or args.same_route_quota:
        command.append("--same-route-429")
    if args.same_route_quota:
        command.append("--same-route-quota")
    subprocess.run(command, check=True)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--inside"]:
        inside(sys.argv[2], "--same-route-429" in sys.argv[3:], "--same-route-quota" in sys.argv[3:])
    else:
        main()
