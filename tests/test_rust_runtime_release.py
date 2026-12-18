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
            "promote", "--sha", "a" * 40,
        ])
        command = MODULE.promote_command(args, "a" * 40, "b" * 40)
        self.assertIn("rollout-rust-http.py", " ".join(command))
        self.assertIn("--previous-sha", command)
        self.assertNotIn("--lease-client", command)
        self.assertNotIn("--trusted-owner-profile", command, "inherit the active profile set under lock")

    def test_rust_promote_carries_all_harness_owner_profiles(self):
        args = MODULE.parser().parse_args([
            "--runtime", "rust-http", "--catalog", "/tmp/herder-fleet",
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

    def test_cli_rejects_non_deployable_revision_before_acquiring_lock(self):
        with tempfile.TemporaryDirectory() as fleet:
            args = ["rollout-rust-http.py", "--fleet-dir", fleet, "--sha", "a" * 40,
                    "--previous-sha", "b" * 40, "--apply"]
            with (patch.object(ROLLOUT_MODULE.sys, "argv", args),
                  patch.object(ROLLOUT_MODULE, "running_release_sha", return_value=None),
                  patch.object(ROLLOUT_MODULE.main_guard, "check_deployable",
                               side_effect=RuntimeError("lineage_unverified")) as guard,
                  patch.object(ROLLOUT_MODULE, "RolloutLock") as lock):
                with self.assertRaisesRegex(RuntimeError, "lineage_unverified"):
                    ROLLOUT_MODULE.main()
                self.assertEqual(guard.call_args.args[1:], ("b" * 40, "a" * 40))
                lock.assert_not_called()

    def test_cli_rechecks_running_revision_under_the_locks(self):
        with tempfile.TemporaryDirectory() as fleet:
            args = ["rollout-rust-http.py", "--fleet-dir", fleet, "--sha", "a" * 40,
                    "--previous-sha", "b" * 40, "--apply"]
            with (patch.object(ROLLOUT_MODULE.sys, "argv", args),
                  patch.object(ROLLOUT_MODULE, "running_release_sha",
                               side_effect=["c" * 40, "d" * 40]),
                  patch.object(ROLLOUT_MODULE.main_guard, "check_deployable") as guard,
                  patch.object(ROLLOUT_MODULE.main_guard, "reconcile_live") as reconcile,
                  patch.object(ROLLOUT_MODULE, "RolloutLock"), \
                  patch.object(ROLLOUT_MODULE, "apply", return_value={"state": "completed"}) as apply_mock):
                ROLLOUT_MODULE.main()
            self.assertEqual(guard.call_count, 2, "early refusal plus the authoritative under-lock check")
            early, under = guard.call_args_list
            self.assertEqual(early.kwargs.get("extra_live_shas"), ["c" * 40])
            self.assertIsNone(early.kwargs.get("fetch"))
            self.assertEqual(under.kwargs.get("extra_live_shas"), ["d" * 40],
                             "the running revision is re-read under the locks")
            self.assertIs(under.kwargs.get("fetch"), False)
            self.assertEqual(reconcile.call_args.args, (None, None, "d" * 40))
            self.assertEqual(apply_mock.call_args.args[0].sha, "a" * 40)


    def test_rust_promote_carries_the_auth_config(self):
        args = MODULE.parser().parse_args([
            "--runtime", "rust-http", "--catalog", "/tmp/herder-fleet",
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
        self.profile = self.root / "owner.json"
        self.profile.write_text(json.dumps({"database": str(self.root / "owner.db")}))
        self.args = Namespace(fleet_dir=self.catalog, unit="agent-herder.service",
                              previous_sha=self.BLUE, sha=self.GREEN, rollback=False,
                              port=18787, owner_profiles=[self.profile],
                              public_origin=None, auth_config=None, web_root=Path("/new/web"),
                              restart_cmd="test-restart")
        self.config.write_bytes(self.config_bytes(self.BLUE, self.blue, 19999))
        self.dropin.write_bytes(ROLLOUT_MODULE.render_service_command(
            self.blue, 19999, [self.profile], Path("/old/web"),
            "https://old.example.test",
        ))
        self.current.symlink_to(self.blue.parent)
        self.addCleanup(patch.stopall)
        patch.object(ROLLOUT_MODULE, "paths", return_value={
            "config": self.config, "current": self.current, "dropin": self.dropin,
        }).start()
        self.run = patch.object(ROLLOUT_MODULE.subprocess, "run").start()
        self.quiesce = patch.object(ROLLOUT_MODULE, "quiesce_unit").start()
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

    def test_promote_checks_mcp_before_receipt(self):
        receipt = self.catalog / "ci-receipts" / f"{self.GREEN}.rust.json"
        def ready(*_args):
            self.assertFalse(receipt.exists())
            return True

        self.probe.side_effect = ready
        result = ROLLOUT_MODULE.apply(self.args, Mock())
        self.assertEqual(self.probe.call_args.args[:2], (18787, "https://old.example.test"))
        self.assertTrue(result["mcpReady"])

    def test_promote_refuses_when_no_snapshot_can_be_restored(self):
        # A Rust->Rust promote without an existing drop-in cannot be rolled back:
        # it must be refused before the unit is stopped, not after the receipt.
        self.dropin.unlink()
        with patch.object(ROLLOUT_MODULE, "candidate",
                          return_value=(self.green, {"binary_sha256": ROLLOUT_MODULE.digest(self.green)})):
            with self.assertRaisesRegex(ValueError, "rust_launch_snapshot_invalid"):
                ROLLOUT_MODULE.apply(self.args, Mock())
        self.run.assert_not_called()
        self.quiesce.assert_not_called()
        self.assertEqual(self.current.resolve(), self.blue.parent)


    def test_systemd_active_without_mcp_restores_old_launch(self):
        old = [self.config.read_bytes(), self.dropin.read_bytes(), self.current.readlink()]
        self.probe.return_value = False
        with patch.object(ROLLOUT_MODULE.time, "monotonic", side_effect=[0, 1, 2, 31]), \
             patch.object(ROLLOUT_MODULE.time, "sleep"):
            with self.assertRaisesRegex(ValueError, "rust_runtime_readback_timeout"):
                ROLLOUT_MODULE.apply(self.args, Mock())
        self.assertEqual(old, [self.config.read_bytes(), self.dropin.read_bytes(), self.current.readlink()])
        self.assertFalse((self.catalog / "ci-receipts" / f"{self.GREEN}.rust.json").exists())

    def test_changed_generation_after_mcp_readback_cannot_be_accepted(self):
        self.generation.side_effect = [(15, "first"), (15, "first"), (15, "second")]
        with self.assertRaisesRegex(ValueError, "rust_runtime_generation_changed"):
            ROLLOUT_MODULE.apply(self.args, Mock())
        self.assertFalse((self.catalog / "ci-receipts" / f"{self.GREEN}.rust.json").exists())

    def test_manual_rollback_restores_saved_origin_profiles_port_and_config(self):
        old = [self.config.read_bytes(), self.dropin.read_bytes(), self.current.readlink()]
        self.args.public_origin = "https://new.example.test"
        ROLLOUT_MODULE.apply(self.args, Mock())
        self.run.reset_mock()
        self.run.return_value.returncode = 0
        self.args.previous_sha, self.args.sha = self.GREEN, self.BLUE
        self.args.rollback = True
        result = ROLLOUT_MODULE.apply(self.args, Mock())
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
        ROLLOUT_MODULE.apply(self.args, Mock())
        self.assertIn(f"--public-origin {ROLLOUT_MODULE.DEFAULT_PUBLIC_ORIGIN}\n",
                      self.dropin.read_text())
        self.assertEqual(self.probe.call_args.args[:2],
                         (18787, ROLLOUT_MODULE.DEFAULT_PUBLIC_ORIGIN))

    def test_explicit_auth_config_is_rendered_into_the_launch(self):
        # An explicit auth file is the way a rollout keeps the built-in OAuth door off.
        self.args.auth_config = Path("/protected/http-auth.json")
        ROLLOUT_MODULE.apply(self.args, Mock())
        self.assertIn(
            " --auth-config /protected/http-auth.json --web-root /new/web"
            " --public-origin https://old.example.test\n",
            self.dropin.read_text(),
        )

    def test_relative_auth_config_cannot_be_rendered(self):
        self.args.auth_config = Path("http-auth.json")
        with self.assertRaisesRegex(ValueError, "rust_auth_config_invalid"):
            ROLLOUT_MODULE.apply(self.args, Mock())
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
