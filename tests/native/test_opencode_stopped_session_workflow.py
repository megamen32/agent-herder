"""Regression for the runner path passed to the OpenCode boundary probe."""
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class StoppedSessionWorkflow(unittest.TestCase):
    def test_runner_binary_path_is_absolute(self):
        workflow = (ROOT / ".github/workflows/opencode-stopped-session.yml").read_text()
        target_dir = next(line.strip().split(": ", 1)[1] for line in workflow.splitlines()
                          if line.strip().startswith("CARGO_TARGET_DIR: "))
        with tempfile.TemporaryDirectory() as workspace:
            # GitHub substitutes the workspace expression, leaving literal
            # characters around it unchanged.
            resolved = Path(target_dir.replace("${{ github.workspace }}", workspace))
            executable = Path(workspace) / "target-rust-core/debug/herder-http"
            executable.parent.mkdir(parents=True)
            executable.touch()
            self.assertEqual(resolved / "debug/herder-http", executable)
            self.assertTrue((resolved / "debug/herder-http").is_file())
