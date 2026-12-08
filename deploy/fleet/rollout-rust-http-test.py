import importlib.util
from pathlib import Path
import tempfile
import unittest
ROOT = Path(__file__).resolve().parents[2]
def load(name, path):
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module
rollout = load("rollout_rust_http", "deploy/fleet/rollout-rust-http.py")
builder = load("build_rust_http", "deploy/fleet/build-rust-http.py")
class CatalogSelection(unittest.TestCase):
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
