#!/usr/bin/env python3
"""CI stand: two packaged Herders, each with the other one's ZCode AHAP runner.

Only the mesh transport and SSO are simulated; no provider, account, phone,
or shared store is used. Each binary opens a database made by its own bootstrap.
"""
import argparse
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler
import json
from pathlib import Path
import shutil
import socket
import socketserver
import subprocess
import tempfile
import threading
import urllib.request

from mcp_external_blackbox import FakeSso, free_port, wait_for_port
from compatibility_contract import major

OWNER = "release-stand-owner"
COOKIE = "owner=test"
REQUIRED_DISCOVERY_FIELDS = {"instance_ref", "node_ref", "harness"}


def send_to_service(path, caller, task_id, body):
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(8)
        stream.connect(str(path))
        stream.sendall(json.dumps({"peer": caller, "task_id": task_id, "body": body}).encode())
        stream.shutdown(socket.SHUT_WR)
        with stream.makefile("rb") as response:
            return json.load(response)


def mesh(stack, local, remote):
    seen = []

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def emit(self, status, value):
            data = json.dumps(value).encode()
            self.send_response(status)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            if self.path == "/v1/peers":
                self.emit(200, {"peers": [remote.key]})
            else:
                self.emit(404, {})

        def do_POST(self):
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if self.path != "/v1/send" or payload["peer"] != remote.key or payload["service"] != "herder":
                self.emit(404, {})
                return
            try:
                reply = send_to_service(remote.socket, local.key, payload["task_id"], payload["body"])
            except (OSError, ValueError):
                self.emit(502, {})
                return
            seen.append((payload["body"]["tool"], reply))
            self.emit(200, reply)

        def log_message(self, *_):
            pass

    server = stack.enter_context(socketserver.ThreadingUnixStreamServer(str(local.root / "mesh"), Handler))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    return seen


class Node:
    def __init__(self, path, binaries, key):
        self.root, self.bins, self.key = path, binaries, key
        path.mkdir(mode=0o700)
        self.socket = path / "herder"
        self.process = None

    def start(self, stack, sso, peer):
        protected = self.root / "herder-owner-home"
        protected.mkdir(mode=0o700)
        seed = json.loads(subprocess.check_output([self.bins / "ahap-owner-bootstrap", protected], timeout=15))
        runner = self.root / "herder_zcode_ahap"
        shutil.copy2(peer.bins / runner.name, runner)
        runner.chmod(0o700)
        owner = {"kind": "zcode", "principal": OWNER, "node": self.root.name,
                 "instance": self.root.name, "executable": str(runner), "code_home": str(self.root),
                 "cwd": str(self.root), "ahap_env": {"AHAP_ZCODE_TRANSPORT": "official-server", "AHAP_ZCODE_CWD": str(self.root)},
                 "fleet_peers": [{"host": peer.root.name, "instance": peer.root.name, "harness": "zcode",
                                  "endpoint": "", "mesh_peer": peer.key}]}
        # Each binary's own bootstrap chooses its authority directory. The
        # trusted profile is required to be a sibling of the database and gate;
        # do not weaken that check or substitute the candidate's layout.
        config = Path(seed.pop("profile_seed")).parent / "profile.json"
        config.write_text(json.dumps({**seed, "owner": owner}))
        config.chmod(0o600)
        self.port = free_port()
        env = {"HOME": str(self.root), "PATH": "/usr/bin:/bin", "HERDER_LEASE_DIR": str(self.root / "leases"),
               "AGENT_HERDER_SSO_CHECK_URL": sso.base + "/check", "AGENT_HERDER_SSO_OWNER": OWNER,
               "AGENT_HERDER_MESHD_SOCKET": str(self.root / "mesh"),
               "AGENT_HERDER_MESHD_SERVICE_SOCKET": str(self.socket),
               "AGENT_HERDER_MESHD_ALLOWED_PEERS": peer.key}
        (self.root / "leases").mkdir(mode=0o700)
        log = stack.enter_context((self.root / "log").open("w"))
        self.process = subprocess.Popen([self.bins / "herder-http", "--listen", f"127.0.0.1:{self.port}",
                                         "--trusted-owner-profile", config], cwd=self.root, env=env, stderr=log)
        stack.callback(self.stop)
        wait_for_port(self.port, self.process)

    def stop(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=5)

    def get(self, route):
        url = f"http://127.0.0.1:{self.port}{route}"
        with urllib.request.urlopen(urllib.request.Request(url, headers={"Cookie": COOKIE}), timeout=20) as reply:
            return json.load(reply)


def verify_discovery(seen, remote, software, ahap_same_major):
    results = [reply["result"] for name, reply in seen if name == "discover_instances" and reply.get("ok")]
    rows = [row for result in results if isinstance(result["complete"], bool)
            for row in result["instances"] if REQUIRED_DISCOVERY_FIELDS <= row.keys()
            and row["node_ref"] == remote.root.name and row["instance_ref"] == remote.root.name
            and row["harness"] == "zcode"]
    assert rows, f"{remote.root.name}: peer discovery lost its contract fields: {seen!r}"
    if ahap_same_major:
        assert any(row.get("methods_count", len(row.get("capabilities", {}).get("methods", []))) > 0
                   for row in rows), f"{remote.root.name}: the other release's AHAP runner did not open: {rows!r}"
    if software:
        assert all(row.get("herder", {}).get("version") == software for row in rows), rows


def exercise(released, candidate, contract_before, contract_after):
    same_ahap = major(contract_before) == major(contract_after)
    with tempfile.TemporaryDirectory(prefix="herder-compat-", dir=Path.home().resolve()) as tmp, ExitStack() as stack:
        old = Node(Path(tmp) / "release", released, "a" * 64)
        new = Node(Path(tmp) / "candidate", candidate, "b" * 64)
        old_calls = mesh(stack, old, new)
        new_calls = mesh(stack, new, old)
        sso = FakeSso()
        stack.callback(sso.close)
        sso.subjects[COOKIE] = OWNER
        try:
            old.start(stack, sso, new)
            new.start(stack, sso, old)
            before, after = old.get("/health"), new.get("/health")
            same_peer = major(before.get("fleetProtocol", "1.0")) == major(after["fleetProtocol"])
            assert after["version"] == subprocess.check_output([candidate / "herder-http", "--version"], text=True).strip()
            first, second = old.get("/api/fleet/hosts"), new.get("/api/fleet/hosts")
            for view, remote in ((first, new), (second, old)):
                row = next(h for h in view["hosts"] if h["hostId"] == remote.root.name)
                if same_peer and same_ahap:
                    assert row["state"] == "ready", view
            verify_discovery(old_calls, new, after["version"], same_ahap)
            verify_discovery(new_calls, old, before.get("version"), same_ahap)
            if same_peer and same_ahap:
                self_row = next(h for h in second["hosts"] if h["hostId"] == new.root.name)
                assert self_row["herder"]["version"] == second["localVersion"] == after["version"], second
            wrong = send_to_service(new.socket, old.key, "mismatch-read",
                                    {"tool": "session_list", "arguments": {}, "herder": {"protocolVersion": "999.0"}})
            assert wrong == {"ok": False, "code": "fleet_protocol_update_peer"}, wrong
        except Exception:
            for node in (old, new):
                log = node.root / "log"
                if log.exists():
                    print(f"{node.root.name} stderr:\n{log.read_text()[-8000:]}", flush=True)
            raise
    print("Released and candidate Herder: fleet and ZCode AHAP in both directions.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("released", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    a = parser.parse_args()
    exercise(a.released.resolve(), a.candidate.resolve(),
             json.loads(a.before.read_text())["ahapVersion"], json.loads(a.after.read_text())["ahapVersion"])
