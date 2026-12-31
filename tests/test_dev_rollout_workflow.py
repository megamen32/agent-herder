"""The dev rollout starts only after a push run of main on this repository."""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/dev-rollout.yml"


class DevRolloutTriggerTests(unittest.TestCase):
    def test_rollout_job_requires_a_push_run_of_main_on_this_repo(self):
        text = WORKFLOW.read_text()
        self.assertIn("github.event.workflow_run.event == 'push'", text)
        self.assertIn("github.event.workflow_run.head_repository.full_name == github.repository", text)
        self.assertIn("github.event.workflow_run.head_branch == 'main'", text)


if __name__ == "__main__": unittest.main()
