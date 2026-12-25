#!/usr/bin/env python3
"""Validate an already packaged candidate without native harness init or sends.

Usage: python3 deploy/fleet/test-build-v1-core.py /absolute/candidate/manifest.json
Only AHAP initialize is sent. OpenCode's startup API-description request uses
a local fixture; delegated provider executables are tripwires and browser uses a fake pin.
Historical TS artifacts retain their own initialize path.
"""
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
from socketserver import TCPServer
import sys
import tempfile
import threading
import time


def digest(path):
    value = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            value.update(chunk)
    return value.hexdigest()


class LoopbackFixtureServer(ThreadingHTTPServer):
    def server_bind(self):
        # Unlike HTTPServer.server_bind, do not resolve a hostname for this
        # literal loopback-only fixture. A test must not depend on reverse DNS.
        TCPServer.server_bind(self)
        host, port = self.server_address
        self.server_name = host
        self.server_port = port


def fixture_server(handler):
    return LoopbackFixtureServer(("127.0.0.1", 0), handler)


def main():
    started = time.monotonic()

    def phase(name, edge):
        # Fixed phase names; keep structured evidence on stdout unchanged.
        print(f"initialize-check {time.monotonic() - started:.3f}s {name} {edge}",
              file=sys.stderr, flush=True)

    phase("hashes", "begin")
    manifest_path = Path(sys.argv[1]).resolve(strict=True)
    manifest = json.loads(manifest_path.read_text())
    artifact = Path(manifest["artifact_root"])
    assert manifest_path == artifact / "manifest.json"
    components = ["core", "bootstrap", "node", "adapter"] + (["compat"] if manifest.get("compat") else [])
    for key in components:
        assert digest(manifest[key]) == manifest["sha256"][key], key
    for harness, path in manifest["adapters"].items():
        assert digest(path) == manifest["sha256"]["adapters"][harness], harness
    assert manifest["adapter"] == manifest["adapters"]["opencode"]
    before = {str(p): (digest(p), p.stat().st_mtime_ns) for p in artifact.rglob("*") if p.is_file()}
    phase("hashes", "end")
    phase("duplicate", "begin")
    builder = Path(__file__).with_name("build-v1-core.py")
    duplicate = subprocess.run([sys.executable, str(builder), "--output", str(artifact),
                               "--source-sha", manifest["source_commit"], "--node", manifest["node"]],
                              capture_output=True, text=True, timeout=10)
    assert duplicate.returncode != 0 and "already exists" in duplicate.stderr, duplicate.stderr
    assert before == {str(p): (digest(p), p.stat().st_mtime_ns) for p in artifact.rglob("*") if p.is_file()}

    phase("duplicate", "end")
    phase("fixture", "begin")
    native = manifest.get("adapter_runtime") == "native-ahap"
    if manifest.get("adapter_runtime") not in (None, "native-ahap"):
        raise ValueError("unknown adapter runtime")
    requests = []

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            requests.append(("GET", self.path))
            expected = "/openapi.json" if native else "/api/config"
            self.send_response(200 if self.path == expected else 500)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            description = {"openapi": "3.1.0", "paths": {
                "/api/session": {"get": {}, "post": {}}, "/api/event": {"get": {}}}}
            self.wfile.write(json.dumps(description if native else {}).encode())

        def do_POST(self):
            requests.append(("POST", self.path))
            self.send_error(500, "Native mutations forbidden in initialize check")

    server = fixture_server(Fixture)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    phase("fixture", "end")
    initialized = {}
    try:
        with tempfile.TemporaryDirectory(prefix="C14-initialize-", dir=artifact.parent) as temporary:
            root = Path(temporary)
            marker = root / "native-command-was-called"
            tripwire = root / "forbidden-native"
            tripwire.write_text("#!/usr/bin/python3\nfrom pathlib import Path\nPath(" + repr(str(marker))
                                + ").write_text('forbidden')\nraise SystemExit(99)\n")
            tripwire.chmod(0o700)
            for harness in ["opencode", "zcode", "codex", "chatgpt", "zai"]:
                home = root / harness
                home.mkdir(mode=0o700)
                zcode_state = home / "zcode-leases"
                zcode_state.mkdir(mode=0o700)
                env = {"PATH": os.defpath, "HOME": str(home), "AHAP_VERSION": "0.1", "AHAP_HARNESS": harness,
                       "AHAP_OPENCODE_BASE_URL": f"http://127.0.0.1:{server.server_port}",
                       "AHAP_CODEX_BIN": str(tripwire), "AHAP_CODEX_CWD": str(home),
                       "AHAP_ZCODE_TRANSPORT": "official-server", "AHAP_ZCODE_CWD": str(home),
                       "AHAP_ZCODE_STATE_DIR": str(zcode_state), "AHAP_ZCODE_LEASE_GENERATION": "1",
                       "AHAP_BROWSER_TRANSPORT": "direct-cdp", "AHAP_BROWSER_PAGE_ID": "1",
                       "AHAP_BROWSER_ACCOUNT_SCOPE": "a" * 64,
                       "AHAP_BROWSER_CDP_WS_URL": f"ws://127.0.0.1:{server.server_port}/forbidden-browser",
                       "AHAP_BROWSER_CDP_CONTEXT_ID": "fixture-context", "AHAP_BROWSER_CDP_TARGET_ID": "fixture-target"}
                request = {"jsonrpc": "2.0", "id": 1, "method": "initialize",
                           "params": {"harness": harness, "ahapVersion": "0.1"}}
                if native:
                    # These are the current Rust adapters' explicit, isolated bindings.
                    env.update(AHAP_HOST_ID="fixture-node", AHAP_INSTANCE_ID="fixture-" + harness,
                               OPENCODE_URL=env["AHAP_OPENCODE_BASE_URL"],
                               CODEX_BIN=str(tripwire), CODEX_HOME=str(home),
                               AGENT_HERDER_HUMAN_STOP_STORE=str(home / "human-stops.json"),
                               CODEX_QUOTA_POLICY=str(home / "quota.json"),
                               AHAP_BROWSER_CDP_WS_URL=f"ws://127.0.0.1:{server.server_port}/devtools/browser/forbidden-browser")
                    command = [manifest["adapters"][harness]]
                    if harness in ("chatgpt", "zai"):
                        command += ["--harness", harness, "--node", "fixture-node",
                                    "--instance", "fixture-" + harness]
                else:
                    # Historical artifact: only ZCode was native.
                    command = ([manifest["adapters"][harness]] if harness == "zcode"
                               else [manifest["node"], manifest["adapters"][harness]])
                phase(harness, "begin")
                result = subprocess.run(command,
                                        input=json.dumps(request) + "\n", text=True,
                                        capture_output=True, cwd=home, env=env, timeout=20)
                assert result.returncode == 0, (harness, result.stderr)
                replies = [json.loads(line) for line in result.stdout.splitlines() if line.strip()]
                assert len(replies) == 1, (harness, replies)
                reply = replies[0]
                assert reply["id"] == 1 and reply["result"]["harness"] == harness, reply
                assert "sendMessage" in reply["result"]["capabilities"]["methods"], reply
                initialized[harness] = reply["result"]["capabilities"]
                assert not marker.exists(), "initialize launched a native executable"
                phase(harness, "end")
            assert requests == [("GET", "/openapi.json" if native else "/api/config")], requests
            if manifest.get("compat"):
                launch = manifest.get("launch_compat") or {}
                assert launch.get("env", {}).get("HERDER_NATIVE_COMMAND") == manifest["core"], launch
                assert launch.get("argv") == [manifest["compat"], "--trusted-owner-profile",
                                              "{protected_owner_profile}"], launch
                # The native core resolves identity against an existing private
                # HOME, like every real profile consumer. The probe profile must
                # also exist: a missing file fails with ENOENT before the trust
                # check, while an existing file with group/other permissions
                # reaches the exact untrusted-profile rejection.
                probe_home = root / "compat-probe-home"
                probe_home.mkdir(mode=0o700)
                untrusted_profile = root / "untrusted-profile"
                untrusted_profile.write_text("{}")
                untrusted_profile.chmod(0o644)
                # The exact packaged core must reject the untrusted profile
                # before any MCP traffic. Empty stdout proves the legacy edge
                # never served a session; the quoted core rejection proves the
                # translator forwarded launcher argv instead of dropping it.
                phase("compat", "begin")
                probe = subprocess.run(
                    [manifest["compat"], "--trusted-owner-profile", str(untrusted_profile)],
                    input="", text=True, capture_output=True, timeout=20,
                    env={"PATH": os.defpath, "HOME": str(probe_home),
                         "HERDER_NATIVE_COMMAND": manifest["core"]})
                assert probe.returncode != 0, (probe.returncode, probe.stdout)
                assert probe.stdout.strip() == "", probe.stdout
                assert "invalid or untrusted scoped launch profile" in probe.stderr, probe.stderr
                phase("compat", "end")
    finally:
        phase("shutdown", "begin")
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)
        phase("shutdown", "end")
    checks = ["all-component-hashes", "duplicate-refusal-unchanged-bytes",
              "five-harness-initialize", "zero-native-executable-launches",
              "zero-native-mutations", "zero-browser-connections"]
    if manifest.get("compat"):
        checks.append("compat-forwards-trusted-profile-argv")
    phase("complete", "begin")
    print(json.dumps({"result": "PASS", "manifest_sha256": digest(manifest_path),
                      "checks": checks,
                      "capabilities": initialized}))


if __name__ == "__main__":
    main()
