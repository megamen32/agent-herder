import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
ROOT = Path(__file__).resolve().parents[2]
def load(name, path):
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module
rollout = load("rollout_rust_http", "deploy/fleet/rollout-rust-http.py")
builder = load("build_rust_http", "deploy/fleet/build-rust-http.py")
class CatalogSelection(unittest.TestCase):
    def test_rollback_checks_target_support_for_upgraded_workflow_store(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            profile = root / "profile.json"
            profile.write_text(f'{{"database":"{root / "owner.db"}"}}')
            binary = root / "herder-http"
            command = rollout.render_service_command(binary, 18787, [profile], root, rollout.DEFAULT_PUBLIC_ORIGIN)
            store = root / "owner.workflows.json"
            store.write_text('{"workflows":[]}')
            with patch.object(rollout.subprocess, "run") as probe:
                rollout.check_rollback_workflows(command, binary)
                probe.assert_not_called()
                store.write_text('{"workflows":null,"herder_workflows_v2":{"workflows":[]}}')
                probe.return_value.returncode = 1
                with self.assertRaisesRegex(ValueError, "workflow_store_rollback_incompatible"):
                    rollout.check_rollback_workflows(command, binary)
                probe.return_value.returncode = 0
                rollout.check_rollback_workflows(command, binary)
                self.assertEqual(probe.call_args.args[0], [str(binary), "--check-workflow-store", str(store)])

    def test_target_catalogs(self):
        self.assertEqual(rollout.catalog_tools("flat"), {"discover_instances", "session_list"})
        self.assertEqual(rollout.catalog_tools("legacy"), {"discover", "sessions"})
    def test_new_manifest_records_flat(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "herder-http"
            binary.write_bytes(b"fixture")
            binary.chmod(0o500)
            manifest = builder.build_candidate(binary, root / "fleet", "a" * 40, 18787)
            self.assertEqual(manifest["catalog"], "flat")
if __name__ == "__main__":
    unittest.main()
