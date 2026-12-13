import importlib.util
import json
import os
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
guard = load("main_guard", "deploy/fleet/main_guard.py")
class LiveRevisionDrift(unittest.TestCase):
    def test_consistent_witnesses_report_no_drift(self):
        self.assertIsNone(guard.live_revision_drift("a" * 40, "a" * 40))
        self.assertIsNone(guard.live_revision_drift("a" * 40, "a" * 40, "a" * 40))
    def test_any_disagreement_is_reported_without_raising(self):
        cases = [
            ("a" * 40, "b" * 40, None),
            ("a" * 40, "a" * 40, "c" * 40),
            ("a" * 40, None, None),
        ]
        for config, link, process in cases:
            with self.subTest(config=config, link=link, process=process):
                drift = guard.live_revision_drift(config, link, process)
                self.assertIsNotNone(drift)
                self.assertEqual(drift["node-config sourceSha"], config)
    def test_reconcile_live_is_advisory_and_journals_the_drift(self):
        with tempfile.TemporaryDirectory() as directory:
            journal = Path(directory) / "journal.jsonl"
            with patch.object(guard, "journal_path", return_value=journal):
                drift = guard.reconcile_live("a" * 40, "b" * 40)
            self.assertIsNotNone(drift)
            event = json.loads(journal.read_text().splitlines()[0])
            self.assertEqual(event["event"], "live_revision_drift")
            self.assertEqual(event["witnesses"]["current symlink"], "b" * 40)
    def test_reconcile_live_does_not_journal_when_consistent(self):
        with tempfile.TemporaryDirectory() as directory:
            journal = Path(directory) / "journal.jsonl"
            with patch.object(guard, "journal_path", return_value=journal):
                self.assertIsNone(guard.reconcile_live("a" * 40, "a" * 40, "a" * 40))
            self.assertFalse(journal.exists())
if __name__ == "__main__":
    unittest.main()
