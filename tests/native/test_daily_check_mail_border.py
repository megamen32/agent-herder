"""Run the recipe's journal reader against a synthetic home, never a live journal."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class MailBorderJournal(unittest.TestCase):
    def test_sender_scope_and_recipient_records_are_distinct(self):
        recipe = (Path(__file__).resolve().parents[2] /
                  "crates/herder/workflows/daily-check.ts").read_text()
        script = recipe.split("const border = `", 1)[1].split("`;", 1)[0]
        rows = [
            {"atMs": 10, "member": "fixture-reader", "missing": ["account"]},
            {"atMs": 10, "member": "fixture-reader", "missing": ["model"]},
            {"atMs": 10, "missing": ["sender project"]},
            {"atMs": 10, "missing": ["sender project"]},
            {"atMs": 10},
            {"atMs": 9, "member": "old-reader", "missing": ["model"]},
        ]
        with tempfile.TemporaryDirectory() as home:
            path = Path(home) / ".local/state/agent-herder/channels/mail-border.jsonl"
            path.parent.mkdir(parents=True)
            path.write_text("\n".join(map(json.dumps, rows)), encoding="utf-8")
            env = {**os.environ, "HOME": home, "USERPROFILE": home}
            result = subprocess.run(
                [sys.executable, "-B", "-c", script, "10"],
                env=env, check=True, capture_output=True, text=True,
            )
        self.assertEqual(json.loads(result.stdout), {
            "count": 5,
            "recipientRecords": 2,
            "senderProjectRecords": 2,
            "unclassifiedRecords": 1,
            "members": [["fixture-reader", 2]],
        })
