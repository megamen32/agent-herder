#!/usr/bin/env python3
"""Actual old/new clients and servers; only the meshd forwarder and inventory are fixtures."""
import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import socket
import socketserver
import subprocess
import tempfile
import threading


def run_json(binary, arg):
    return json.loads(subprocess.check_output([binary, arg], timeout=30))


def definition_referenced(schema, container, name):
    """Return whether the remaining schema still points at a removed definition."""
    escaped = name.replace("~", "~0").replace("/", "~1")
    pointer = f"#/{container}/{escaped}"

    def contains(value):
        if isinstance(value, dict):
            ref = value.get("$ref")
            if isinstance(ref, str) and (ref == pointer or ref.startswith(pointer + "/")):
                return True
            return any(contains(child) for child in value.values())
        if isinstance(value, list):
            return any(contains(child) for child in value)
        return False

    return contains(schema)


def removed_fields(before, after, path=""):
    """Detect removed wire members, live definitions, and new required fields."""
    errors = []
    for key in ("methods", "properties", "$defs", "definitions"):
        old, new = before.get(key, {}), after.get(key, {})
        for name, old_child in old.items():
            child_path = f"{path}/{key}/{name}"
            if name not in new:
                if key not in ("$defs", "definitions") or definition_referenced(after, key, name):
                    errors.append(f"removed {child_path}")
            else:
                errors.extend(removed_fields(old_child, new[name], child_path))
    old_required, new_required = before.get("required"), after.get("required")
    if isinstance(new_required, list):
        for name in sorted(set(new_required) - set(old_required or [])):
            errors.append(f"new required field {path}/{name}")
    for key in ("initialize", "shutdown", "params", "result", "items", "event", "error"):
        if isinstance(before.get(key), dict):
            if not isinstance(after.get(key), dict):
                errors.append(f"removed {path}/{key}")
            else:
                errors.extend(removed_fields(before[key], after[key], f"{path}/{key}"))
    for key in ("oneOf", "anyOf", "allOf"):
        if isinstance(before.get(key), list) and isinstance(after.get(key), list):
            for i, (old, new) in enumerate(zip(before[key], after[key])):
                if isinstance(old, dict) and isinstance(new, dict):
                    errors.extend(removed_fields(old, new, f"{path}/{key}/{i}"))
    return errors


def same_major(before, after):
    return before.partition(".")[0] == after.partition(".")[0]


@contextmanager
def process(args):
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        try:
            yield child
        finally:
            child.kill()


class Forwarder(socketserver.StreamRequestHandler):
    def handle(self):
        method, path, _ = self.rfile.readline().split()
        headers = {}
        for line in iter(self.rfile.readline, b"\r\n"):
            key, value = line.split(b":", 1)
            headers[key.lower()] = value.strip()
        if (method, path) == (b"GET", b"/v1/peers"):
            answer = json.dumps({"peers": ["a" * 64]}).encode()
        elif (method, path) == (b"POST", b"/v1/send"):
            request = json.loads(self.rfile.read(int(headers[b"content-length"])))
            assert request.pop("service") == "herder"
            if self.server.versioned:
                hello = request["body"]["herder"]
                assert hello["version"] and hello["protocolVersion"] and "discover_instances" in hello["capabilities"], hello
            with socket.socket(socket.AF_UNIX) as upstream:
                upstream.settimeout(4)
                upstream.connect(str(self.server.upstream))
                upstream.sendall(json.dumps(request).encode())
                upstream.shutdown(socket.SHUT_WR)
                with upstream.makefile("rb") as stream:
                    answer = stream.read()
        else:
            raise AssertionError((method, path))
        self.wfile.write(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n" + answer)


def peer(client, server, folder, versioned):
    downstream, upstream = folder / "in.sock", folder / "out.sock"
    with process([server, "serve", upstream]) as service:
        assert service.stdout.readline().strip() == "ready"
        with socketserver.UnixStreamServer(str(downstream), Forwarder) as forwarder:
            forwarder.upstream = upstream
            forwarder.versioned = versioned
            thread = threading.Thread(target=forwarder.serve_forever)
            thread.start()
            try:
                return json.loads(subprocess.check_output([client, "call", downstream], timeout=20))
            finally:
                forwarder.shutdown()
                thread.join()


def adapter(bridge, runner, folder):
    config = folder / "adapter.json"
    config.write_text(json.dumps({"adapters": [{
        "instance_id": "test", "harness": "zcode", "executable": str(runner),
        "cwd": str(folder), "env": {
            "HOME": str(folder), "AHAP_ZCODE_CWD": str(folder),
            "AHAP_ZCODE_TRANSPORT": "official-server",
        }
    }]}))
    requests = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize",
         "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                    "clientInfo": {"name": "compatibility", "version": "1"}}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
         "params": {"name": "ahap_list_adapters", "arguments": {}}},
    ]
    completed = subprocess.run([bridge, "--config", config], check=True, text=True, timeout=40,
                               input="".join(json.dumps(r) + "\n" for r in requests),
                               stdout=subprocess.PIPE)
    rows = {r.get("id"): r for r in map(json.loads, completed.stdout.splitlines())}
    assert rows[1]["result"]["serverInfo"]["name"] == "herder-ahap-mcp", rows
    result = rows[2]["result"]
    entries = json.loads(result["content"][0]["text"])
    assert "listSessions" in entries[0]["capabilities"]["methods"], entries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("released_tools", type=Path)
    parser.add_argument("released_package", type=Path)
    parser.add_argument("candidate_tools", type=Path)
    args = parser.parse_args()
    old, package, new = (p.resolve() for p in (args.released_tools, args.released_package, args.candidate_tools))
    before = run_json(old / "herder_ahap_mcp", "--contract")
    after = run_json(new / "herder_ahap_mcp", "--contract")
    ahap_compatible = same_major(before["ahapVersion"], after["ahapVersion"])
    if ahap_compatible:
        errors = removed_fields(before, after)
        if errors:
            raise AssertionError("\n".join(errors))
        for supervisor, runner in ((new, package), (old, new)):
            with tempfile.TemporaryDirectory(prefix="ahap-compat-") as directory:
                adapter(supervisor / "herder_ahap_mcp", runner / "herder_zcode_ahap", Path(directory))
            print(f"AHAP compatible: {supervisor.name} -> {runner.name}", flush=True)
    else:
        print("AHAP intentionally changed major; cross-major adapters are not expected to connect")
    # Ping itself remains the stable entry point even when the data protocol changes.
    for client, server in ((new, old), (old, new)):
        with tempfile.TemporaryDirectory(prefix="peer-compat-") as directory:
            hello = peer(client / "released_peer", server / "released_peer", Path(directory), client == new)
        if server == new:
            assert hello["herder"]["version"] and hello["herder"]["protocolVersion"], hello
        print(f"Peer compatible: {client.name} -> {server.name}", flush=True)


if __name__ == "__main__":
    main()
