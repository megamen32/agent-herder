from argparse import Namespace
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
import os
import tempfile
from threading import Thread
import unittest
from unittest.mock import Mock, patch
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("dev_release", ROOT / "deploy/fleet/dev-release.py")
MODULE = importlib.util.module_from_spec(SPEC)
assert SPEC and SPEC.loader
SPEC.loader.exec_module(MODULE)

BUILD_SPEC = importlib.util.spec_from_file_location(
    "build_rust_http", ROOT / "deploy/fleet/build-rust-http.py"
)
BUILD_MODULE = importlib.util.module_from_spec(BUILD_SPEC)
assert BUILD_SPEC and BUILD_SPEC.loader
BUILD_SPEC.loader.exec_module(BUILD_MODULE)

ROLLOUT_SPEC = importlib.util.spec_from_file_location(
    "rollout_rust_http", ROOT / "deploy/fleet/rollout-rust-http.py"
)
ROLLOUT_MODULE = importlib.util.module_from_spec(ROLLOUT_SPEC)
assert ROLLOUT_SPEC and ROLLOUT_SPEC.loader
ROLLOUT_SPEC.loader.exec_module(ROLLOUT_MODULE)


class RustRuntimeReleaseTests(unittest.TestCase):
    def test_parser_exposes_rust_runtime_mode(self):
        args = MODULE.parser().parse_args(["--runtime", "rust-http", "status"])
        self.assertEqual(args.runtime, "rust-http")

    def test_rust_promote_uses_rust_rollout_coordinator(self):
        args = MODULE.parser().parse_args([
            "--runtime", "rust-http", "--catalog", "/tmp/herder-fleet",
            "--release-proof", "/tmp/proof.json", "promote", "--sha", "a" * 40,
        ])
        command = MODULE.promote_command(args, "a" * 40, "b" * 40)
        self.assertIn("rollout-rust-http.py", " ".join(command))
        self.assertIn("--previous-sha", command)
        self.assertIn("--release-proof", command)

    def test_rust_promote_carries_all_harness_owner_profiles(self):
        args = MODULE.parser().parse_args([
            "--runtime", "rust-http", "--catalog", "/tmp/herder-fleet",
            "--release-proof", "/tmp/proof.json",
            "--trusted-owner-profile", "/profiles/codex.json",
            "--trusted-owner-profile", "/profiles/zcode.json",
            "--trusted-owner-profile", "/profiles/chatgpt.json",
            "promote", "--sha", "a" * 40,
        ])
        command = MODULE.promote_command(args, "a" * 40, "b" * 40)
        profiles = [
            command[index + 1]
            for index, value in enumerate(command[:-1])
            if value == "--trusted-owner-profile"
        ]
        self.assertEqual(profiles, [
            "/profiles/codex.json",
            "/profiles/zcode.json",
            "/profiles/chatgpt.json",
        ])

    def test_rust_promote_carries_the_auth_config(self):
        args = MODULE.parser().parse_args([
            "--runtime", "rust-http", "--catalog", "/tmp/herder-fleet",
            "--release-proof", "/tmp/proof.json",
            "--public-origin", "https://herder.example.test",
            "--auth-config", "/protected/http-auth.json",
            "promote", "--sha", "a" * 40,
        ])
        command = MODULE.promote_command(args, "a" * 40, "b" * 40)
        self.assertEqual(command[command.index("--auth-config") + 1], "/protected/http-auth.json")

    def test_rust_build_uses_immutable_binary_stager(self):
        args = MODULE.parser().parse_args([
            "--runtime", "rust-http", "--rust-binary", "/opt/herder-http",
            "--catalog", "/tmp/herder-fleet", "build", "--sha", "a" * 40,
        ])
        command = MODULE.build_command(args, "a" * 40)
        self.assertIn("build-rust-http.py", " ".join(command))
        self.assertIn("--binary", command)

    def test_candidate_manifest_binds_binary_digest(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            binary = root / "herder-http"
            binary.write_bytes(b"rust-runtime")
            binary.chmod(0o500)
            catalog = root / "fleet"
            manifest = BUILD_MODULE.build_candidate(binary, catalog, "a" * 40, 18787)
            self.assertEqual(manifest["runtime"], "rust-http")
            self.assertEqual(manifest["binary_sha256"], BUILD_MODULE.digest(binary))
            self.assertTrue((catalog / "releases" / ("a" * 40) / "herder-http").is_file())

    def test_rust_rollout_pins_canonical_public_origin(self):
        rendered = ROLLOUT_MODULE.render_service_command(
            Path("/release/herder-http"),
            18787,
            [],
            Path("/web"),
            "https://herder.example.test",
        ).decode()
        self.assertIn("--public-origin https://herder.example.test", rendered)
        self.assertNotIn("--public-origin http://127.0.0.1:18787", rendered)


class RustRolloutAcceptanceTests(unittest.TestCase):
    BLUE = "b" * 40
    GREEN = "a" * 40

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.catalog = self.root / "fleet"
        self.blue = self.make_release(self.BLUE)
        self.green = self.make_release(self.GREEN)
        self.config = self.catalog / "node-config.json"
        self.current = self.catalog / "current"
        self.dropin = self.root / "service.d/zzzz-rust-runtime.conf"
        self.dropin.parent.mkdir()
        self.args = Namespace(fleet_dir=self.catalog, unit="agent-herder.service",
                              previous_sha=self.BLUE, sha=self.GREEN, rollback=False,
                              port=18787, owner_profiles=[Path("/new/owner.json")],
                              public_origin=None, auth_config=None, web_root=Path("/new/web"),
                              restart_cmd="test-restart")
        self.config.write_bytes(self.config_bytes(self.BLUE, self.blue, 19999))
        self.dropin.write_bytes(ROLLOUT_MODULE.render_service_command(
            self.blue, 19999, [Path("/old/owner.json")], Path("/old/web"),
            "https://old.example.test",
        ))
        self.current.symlink_to(self.blue.parent)
        self.gate = Mock()
        self.addCleanup(patch.stopall)
        patch.object(ROLLOUT_MODULE, "paths", return_value={
            "config": self.config, "current": self.current, "dropin": self.dropin,
        }).start()
        self.run = patch.object(ROLLOUT_MODULE.subprocess, "run").start()
        self.generation = patch.object(ROLLOUT_MODULE, "active_generation", return_value=(15, "new")).start()
        self.probe = patch.object(ROLLOUT_MODULE, "mcp_ready", return_value=True).start()

    def make_release(self, sha):
        staged = self.catalog / "releases" / sha / "herder-http"
        staged.parent.mkdir(parents=True)
        staged.write_bytes(sha.encode())
        (staged.parent / "rust-runtime.json").write_text(json.dumps({
            "runtime": "rust-http", "source_sha": sha,
            "binary_sha256": ROLLOUT_MODULE.digest(staged),
        }))
        return staged

    def config_bytes(self, sha, binary, port):
        return json.dumps({"sourceSha": sha, "runtime": "rust-http", "unit": self.args.unit,
                           "binary": str(binary), "binarySha256": ROLLOUT_MODULE.digest(binary),
                           "port": port, "unrelated": "preserved on rollback"}).encode()

    def test_promote_checks_lineage_authority_and_mcp_before_receipt(self):
        self.gate.check.side_effect = lambda: self.assertFalse(
            (self.catalog / "ci-receipts" / f"{self.GREEN}.rust.json").exists())
        result = ROLLOUT_MODULE.apply(self.args, self.gate)
        self.gate.candidate_descends_from.assert_called_once_with(self.BLUE, self.GREEN)
        self.gate.check.assert_called_once()
        self.assertEqual(self.gate.compare_revision.call_args_list[-1].args, (self.config, self.GREEN))
        self.assertEqual(self.probe.call_args.args[:2], (18787, "https://old.example.test"))
        self.assertTrue(result["mcpReady"])

    def test_lineage_failure_cannot_restart_or_modify_current(self):
        self.gate.candidate_descends_from.side_effect = RuntimeError("lineage_unverified")
        with self.assertRaisesRegex(RuntimeError, "lineage_unverified"):
            ROLLOUT_MODULE.apply(self.args, self.gate)
        self.run.assert_not_called()
        self.assertEqual(self.current.resolve(), self.blue.parent)

    def test_systemd_active_without_mcp_restores_old_launch(self):
        old = [self.config.read_bytes(), self.dropin.read_bytes(), self.current.readlink()]
        self.probe.return_value = False
        with patch.object(ROLLOUT_MODULE.time, "monotonic", side_effect=[0, 1, 2, 31]), \
             patch.object(ROLLOUT_MODULE.time, "sleep"):
            with self.assertRaisesRegex(ValueError, "rust_runtime_readback_timeout"):
                ROLLOUT_MODULE.apply(self.args, self.gate)
        self.assertEqual(old, [self.config.read_bytes(), self.dropin.read_bytes(), self.current.readlink()])
        self.assertFalse((self.catalog / "ci-receipts" / f"{self.GREEN}.rust.json").exists())

    def test_changed_generation_after_authority_check_cannot_be_accepted(self):
        self.generation.side_effect = [(15, "first"), (15, "first"), (15, "second")]
        with self.assertRaisesRegex(ValueError, "rust_runtime_generation_changed"):
            ROLLOUT_MODULE.apply(self.args, self.gate)
        self.assertFalse((self.catalog / "ci-receipts" / f"{self.GREEN}.rust.json").exists())

    def test_manual_rollback_restores_saved_origin_profiles_port_and_config(self):
        old = [self.config.read_bytes(), self.dropin.read_bytes(), self.current.readlink()]
        self.args.public_origin = "https://new.example.test"
        ROLLOUT_MODULE.apply(self.args, self.gate)
        self.gate.reset_mock()
        self.args.previous_sha, self.args.sha = self.GREEN, self.BLUE
        self.args.rollback = True
        result = ROLLOUT_MODULE.apply(self.args, self.gate)
        self.gate.candidate_descends_from.assert_not_called()
        self.assertEqual(old, [self.config.read_bytes(), self.dropin.read_bytes(), self.current.readlink()])
        self.assertEqual(self.probe.call_args.args[:2], (19999, "https://old.example.test"))
        self.assertEqual(result["sha"], self.BLUE)

    def test_first_rust_rollout_pins_the_public_https_origin(self):
        # No earlier Rust launch to inherit from: the public HTTPS origin keeps
        # the built-in OAuth door on instead of an unlocked loopback origin.
        current = json.loads(self.config.read_bytes())
        current["runtime"] = "node"
        self.config.write_bytes(json.dumps(current).encode())
        self.dropin.unlink()
        ROLLOUT_MODULE.apply(self.args, self.gate)
        self.assertIn(f"--public-origin {ROLLOUT_MODULE.DEFAULT_PUBLIC_ORIGIN}\n",
                      self.dropin.read_text())
        self.assertEqual(self.probe.call_args.args[:2],
                         (18787, ROLLOUT_MODULE.DEFAULT_PUBLIC_ORIGIN))

    def test_explicit_auth_config_is_rendered_into_the_launch(self):
        # An explicit auth file is the way a rollout keeps the built-in OAuth door off.
        self.args.auth_config = Path("/protected/http-auth.json")
        ROLLOUT_MODULE.apply(self.args, self.gate)
        self.assertIn(
            " --auth-config /protected/http-auth.json --web-root /new/web"
            " --public-origin https://old.example.test\n",
            self.dropin.read_text(),
        )

    def test_relative_auth_config_cannot_be_rendered(self):
        self.args.auth_config = Path("http-auth.json")
        with self.assertRaisesRegex(ValueError, "rust_auth_config_invalid"):
            ROLLOUT_MODULE.apply(self.args, self.gate)
        self.run.assert_not_called()


class RustMcpProbeTests(unittest.TestCase):
    def test_probe_requires_native_tools_list_at_canonical_origin(self):
        observed = []
        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                observed.append((self.path, self.headers["Host"], self.headers["Origin"],
                                 json.loads(self.rfile.read(int(self.headers["Content-Length"]))),
                                 self.headers["Mcp-Method"], self.headers["MCP-Protocol-Version"]))
                self.send_response(200)
                self.end_headers()
                self.wfile.write(self.server.body)
            def log_message(self, *args):
                pass

        with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
            server.body = b'{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"discover_instances"},{"name":"session_list"}]}}'
            worker = Thread(target=server.serve_forever, daemon=True)
            worker.start()
            try:
                origin = "https://herder.example.test"
                self.assertTrue(ROLLOUT_MODULE.mcp_ready(server.server_port, origin, 2.0))
                self.assertEqual(observed[0][:3], ("/mcp", "herder.example.test", origin))
                self.assertEqual(observed[0][3]["method"], "tools/list")
                self.assertEqual(observed[0][4:], ("tools/list", "2026-07-28"))
                self.assertEqual(observed[0][3]["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"], "2026-07-28")
                server.body = b'{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}'
                self.assertFalse(ROLLOUT_MODULE.mcp_ready(server.server_port, origin, 2.0))
                server.body = b'{"jsonrpc":"2.0","id":1,"error":{"code":-32603}}'
                self.assertFalse(ROLLOUT_MODULE.mcp_ready(server.server_port, origin, 2.0))
            finally:
                server.shutdown()
                worker.join()

    def test_probe_accepts_the_oauth_challenge_of_a_locked_door(self):
        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                self.rfile.read(int(self.headers["Content-Length"]))
                self.send_response(401)
                if self.server.challenge:
                    self.send_header("WWW-Authenticate", self.server.challenge)
                self.end_headers()
                self.wfile.write(b'{"code":"unauthorized","effect":"none"}')
            def log_message(self, *args):
                pass

        origin = "https://herder.example.test"
        with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
            worker = Thread(target=server.serve_forever, daemon=True)
            worker.start()
            try:
                server.challenge = (
                    f'Bearer resource_metadata="{origin}/.well-known/oauth-protected-resource/mcp"'
                )
                self.assertTrue(ROLLOUT_MODULE.mcp_ready(server.server_port, origin, 2.0))
                server.challenge = (
                    'Bearer resource_metadata="https://other.example.test/.well-known/oauth-protected-resource/mcp"'
                )
                self.assertFalse(ROLLOUT_MODULE.mcp_ready(server.server_port, origin, 2.0))
                server.challenge = None
                self.assertFalse(ROLLOUT_MODULE.mcp_ready(server.server_port, origin, 2.0))
            finally:
                server.shutdown()
                worker.join()


if __name__ == "__main__":
    unittest.main()
