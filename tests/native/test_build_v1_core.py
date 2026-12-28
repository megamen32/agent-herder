"""A fresh V1 package needs only pinned native executables, not retired TS output."""
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import re
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("build_v1_core", ROOT / "deploy/fleet/build-v1-core.py")
builder = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(builder)
PROBE_SPEC = importlib.util.spec_from_file_location("test_build_v1_probe", ROOT / "deploy/fleet/test-build-v1-core.py")
probe_module = importlib.util.module_from_spec(PROBE_SPEC)
PROBE_SPEC.loader.exec_module(probe_module)


# Only these fixed test-probe phase markers may be exposed after a timeout.
# No arbitrary child output, filesystem paths, environment, or payloads.
PHASE_MARKER = re.compile(
    r"^initialize-check (?:[0-9]{1,6}\.[0-9]{3})s (?:hashes|duplicate|fixture|opencode|zcode|codex|chatgpt|zai|compat|shutdown|complete) (?:begin|end)$"
)


def timeout_evidence(failure):
    stderr = failure.stderr or b""
    stdout = failure.stdout or b""
    if isinstance(stderr, bytes):
        stderr = stderr.decode("utf-8", errors="replace")
    phases = [line for line in stderr.splitlines() if PHASE_MARKER.fullmatch(line)]
    return f"partial stdout={len(stdout)} bytes (redacted); phases:\n" + "\n".join(phases[-24:])


class NativeBuildTest(unittest.TestCase):
    def fixture(self, root):
        marker = root / "node-was-executed"
        paths = {}
        for name in ("core", "bootstrap", "node", "opencode_ahap", "codex_ahap", "browser_ahap", "zcode_ahap"):
            path = root / name
            path.write_bytes(f"#!/bin/sh\ntouch '{marker}'\nexit 99 # {name}\n".encode())
            path.chmod(0o700)
            paths[name] = path
        return SimpleNamespace(
            output=root / "candidate",
            source_sha=subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
            compiled_dir=root / "removed-ts-output",
            compat=None,
            **paths,
        ), marker

    def test_build_uses_native_inputs_and_never_runs_a_ts_bundler(self):
        with tempfile.TemporaryDirectory() as temporary:
            args, marker = self.fixture(Path(temporary).resolve())
            result = builder.build(args)
            manifest = json.loads(Path(result["manifest"]).read_text())
            self.assertFalse(marker.exists())
            self.assertFalse(args.compiled_dir.exists())
            names = {
                "opencode": ("herder_ahap_opencode", args.opencode_ahap),
                "codex": ("herder_codex_cli_ahap", args.codex_ahap),
                "browser": ("herder-browser", args.browser_ahap),
                "zcode": ("herder_zcode_ahap", args.zcode_ahap),
            }
            for kind, (name, original) in names.items():
                with self.subTest(kind=kind):
                    path = Path(manifest["adapters"][kind])
                    self.assertEqual(path.name, name)
                    self.assertEqual(path.read_bytes(), original.read_bytes())
                    self.assertEqual(path.stat().st_mode & 0o777, 0o500)
                    self.assertEqual(manifest["sha256"]["adapters"][kind], hashlib.sha256(path.read_bytes()).hexdigest())
            self.assertEqual(manifest["adapter"], manifest["adapters"]["opencode"])
            for kind in ("chatgpt", "zai"):
                self.assertEqual(manifest["adapters"][kind], manifest["adapters"]["browser"])
            self.assertEqual(manifest["adapter_runtime"], "native-ahap")
            self.assertEqual(manifest["build_inputs"]["compiled_entrypoint_sha256"], {})
            self.assertEqual(manifest["source_commit"], args.source_sha)
            self.assertEqual(manifest["core_release"]["core_sha256"], manifest["sha256"]["core"])
            with self.assertRaises(FileExistsError):
                builder.build(args)

    def test_loopback_fixture_does_not_resolve_hostname(self):
        with patch("socket.getfqdn", side_effect=AssertionError("fixture tried reverse DNS")):
            with probe_module.fixture_server(probe_module.BaseHTTPRequestHandler) as server:
                self.assertEqual(server.server_address[0], "127.0.0.1")
                self.assertEqual(server.server_name, "127.0.0.1")
                self.assertGreater(server.server_port, 0)
                self.assertEqual(server.server_port, server.server_address[1])

    def test_timeout_evidence_reports_only_bounded_fixture_phases(self):
        phase = "initialize-check 0.123s opencode begin"
        failure = subprocess.TimeoutExpired(["fixture"], 30, output=b"private output",
                                            stderr=("private stderr\n" + "\n".join([phase] * 30)).encode())
        evidence = timeout_evidence(failure)
        self.assertIn("partial stdout=14 bytes (redacted)", evidence)
        self.assertEqual(evidence.count(phase), 24)
        self.assertNotIn("private", evidence)

    def test_initializer_uses_native_commands_and_bound_fixture_environment(self):
        with tempfile.TemporaryDirectory() as temporary:
            args, marker = self.fixture(Path(temporary).resolve())
            runner = r"""#!/usr/bin/python3
import json, os, sys, urllib.request
harness = os.environ["AHAP_HARNESS"]
if harness == "opencode":
    assert os.environ["AHAP_HOST_ID"] and os.environ["AHAP_INSTANCE_ID"]
    with urllib.request.urlopen(os.environ["OPENCODE_URL"] + "/openapi.json", timeout=5) as response:
        assert json.load(response)["paths"]["/api/session"]["post"] == {}
elif harness == "codex":
    for key in ("CODEX_BIN", "CODEX_HOME", "AGENT_HERDER_HUMAN_STOP_STORE", "CODEX_QUOTA_POLICY"):
        assert os.path.isabs(os.environ[key])
elif harness in ("chatgpt", "zai"):
    assert sys.argv[1:3] == ["--harness", harness]
    assert sys.argv[3] == "--node" and sys.argv[5] == "--instance"
    assert os.environ["AHAP_BROWSER_CDP_WS_URL"].startswith("ws://127.0.0.1:")
    assert "/devtools/browser/" in os.environ["AHAP_BROWSER_CDP_WS_URL"]
else:
    assert harness == "zcode" and os.environ["AHAP_ZCODE_TRANSPORT"] == "official-server"
request = json.loads(sys.stdin.readline())
assert request["method"] == "initialize" and request["params"]["harness"] == harness
print(json.dumps({"jsonrpc":"2.0","id":request["id"],"result":{"harness":harness,"capabilities":{"methods":["sendMessage"]}}}))
"""
            for kind in builder.RUST_ADAPTERS:
                getattr(args, kind + "_ahap").write_text(runner)
            result = builder.build(args)
            try:
                probe = subprocess.run(
                    ["python3", str(ROOT / "deploy/fleet/test-build-v1-core.py"), result["manifest"]],
                    text=True, capture_output=True, timeout=30,
                )
            except subprocess.TimeoutExpired as failure:
                raise self.failureException("initialize probe timed out: " + timeout_evidence(failure)) from None
            self.assertEqual(probe.returncode, 0, probe.stderr)
            phases = [line.split(" ", 2)[2] for line in probe.stderr.splitlines()
                      if PHASE_MARKER.fullmatch(line)]
            self.assertEqual(phases, [f"{name} {edge}" for name in
                                     ("hashes", "duplicate", "fixture", "opencode", "zcode",
                                      "codex", "chatgpt", "zai", "shutdown", "complete")
                                     for edge in (("begin",) if name == "complete" else ("begin", "end"))])
            evidence = json.loads(probe.stdout)
            self.assertEqual(evidence["result"], "PASS")
            self.assertEqual(set(evidence["capabilities"]), {"opencode", "zcode", "codex", "chatgpt", "zai"})
            self.assertFalse(marker.exists())

    def test_missing_native_binary_refuses_before_writing_manifest(self):
        with tempfile.TemporaryDirectory() as temporary:
            args, marker = self.fixture(Path(temporary).resolve())
            args.opencode_ahap.unlink()
            with self.assertRaises(FileNotFoundError):
                builder.build(args)
            self.assertFalse(args.output.exists())
            self.assertFalse(marker.exists())
