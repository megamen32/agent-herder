import importlib.util
import json
import os
import tempfile
import unittest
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
            "https://agent.bezrabotnyi.com",
        ).decode()
        self.assertIn("--public-origin https://agent.bezrabotnyi.com", rendered)
        self.assertNotIn("--public-origin http://127.0.0.1:18787", rendered)


if __name__ == "__main__":
    unittest.main()
