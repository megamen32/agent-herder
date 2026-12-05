import json
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]


class RustOwnerEntrypoints(unittest.TestCase):
    def test_owner_launchers_select_rust(self):
        package = json.loads((ROOT / "package.json").read_text())
        self.assertIn("crates/herder-http/", package["scripts"]["start"])
        unit = (ROOT / "deploy/systemd/agent-herder.service").read_text()
        self.assertRegex(unit, r"ExecStart=[^\n]+/herder-http ")
        self.assertNotIn("node dist/index.js", package["scripts"]["inspect"])
        self.assertNotIn("acquireAgentHerderSingleton()", (ROOT / "src/index.ts").read_text())


if __name__ == "__main__":
    unittest.main()
