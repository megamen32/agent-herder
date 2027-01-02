"""Regression for the runner path passed to the OpenCode boundary probe."""
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


def native_recovery():
    workflow = (ROOT / ".github/workflows/fleet-session.yml").read_text()
    return workflow.split("\n  native-recovery:\n", 1)[1].split("\n  integration-macos:", 1)[0]


class StoppedSessionWorkflow(unittest.TestCase):
    def test_stopped_session_runs_inside_the_existing_native_lane(self):
        native = native_recovery()
        self.assertIn("github.event.pull_request.head.repo.full_name != github.repository", native)
        self.assertIn("vars.INTEGRATION_CI == 'off'", native)
        self.assertIn("@opencode/cli-linux-x64@2.6.7", native)
        self.assertIn("tests/native/launch.py", native)
        self.assertIn('--http "$CARGO_TARGET_DIR/debug/herder-http"', native)
        probe = 'tests/native/opencode_stopped_session_probe.py'
        self.assertEqual(native.count(probe), 1)
        self.assertLess(native.index(probe), native.index("Remember which files passed"))
        self.assertFalse((ROOT / ".github/workflows/opencode-stopped-session.yml").exists())

    def test_runner_binary_path_is_absolute(self):
        workflow = native_recovery()
        target_dir = next(line.strip().split(": ", 1)[1] for line in workflow.splitlines()
                          if line.strip().startswith("CARGO_TARGET_DIR: "))
        with tempfile.TemporaryDirectory() as workspace:
            # GitHub substitutes the workspace expression, leaving literal
            # characters around it unchanged.
            resolved = Path(target_dir.replace("${{ github.workspace }}", workspace))
            executable = Path(workspace) / "target-browser/debug/herder-http"
            executable.parent.mkdir(parents=True)
            executable.touch()
            self.assertEqual(resolved / "debug/herder-http", executable)
            self.assertTrue((resolved / "debug/herder-http").is_file())
