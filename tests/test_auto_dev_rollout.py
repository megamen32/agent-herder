import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("auto_dev_rollout", ROOT / "deploy/fleet/auto-dev-rollout.py")
MODULE = importlib.util.module_from_spec(SPEC)
assert SPEC and SPEC.loader
SPEC.loader.exec_module(MODULE)


class AutoDevRolloutTests(unittest.TestCase):
    def test_failed_target_rolls_back_and_batch_receipt_keeps_both_targets(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            config = root / "targets.json"
            command = ["python3", "-c", "import json,sys; print(json.dumps({'revision': sys.argv[1]}))", "{sha}"]
            config.write_text(json.dumps({"targets": [
                {"name": "good", "promote": command, "verify": command, "rollback": command},
                {"name": "bad", "promote": ["false", "{sha}"], "verify": command, "rollback": command},
            ]}))
            sha = "a" * 40
            self.assertEqual(MODULE.rollout(config, sha, root / "receipts"), 1)
            receipt = json.loads((root / "receipts" / f"{sha}.json").read_text())
            self.assertEqual(receipt["state"], "failed")
            self.assertEqual([item["state"] for item in receipt["targets"]], ["completed", "failed"])
            self.assertEqual(receipt["targets"][1]["rollbackState"], "completed")


if __name__ == "__main__": unittest.main()
