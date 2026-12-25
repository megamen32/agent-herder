import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/main_compiles_mail.py"
sys.path.insert(0, str(SCRIPT.parent))
from main_compiles_mail import author, broken, lines  # noqa: E402

LINK = "Claude-Session: https://claude.ai/code/"


def run(number, conclusion):
    return {"run_number": number, "conclusion": conclusion, "head_sha": f"sha{number}", "html_url": f"https://x/{number}"}


class MainCompilesMail(unittest.TestCase):
    def test_only_the_newest_finished_run_counts(self):
        cases = [([], None), ([(1, "failure")], 1), ([(2, "success"), (1, "failure")], None),
                 ([(3, "cancelled"), (2, "failure"), (1, "success")], 2), ([(3, None), (2, "timed_out")], 2)]
        for runs, want in cases:
            got = broken([run(*each) for each in runs])
            self.assertEqual(got and got["run_number"], want, runs)

    def test_the_last_named_session_is_the_author(self):
        self.assertEqual(author(f"T (#1)\n\n* a\n\n{LINK}session_01a\n\n* b\n\n{LINK}session_02b\n"), "session_02b")
        self.assertIsNone(author("T (#1)\n\nCo-authored-by: Mavis <Mavis@local>"))

    def test_without_a_session_the_letter_goes_to_everyone(self):
        [letter] = lines(run(1, "failure"), "T (#1)", "now")
        self.assertNotIn("to", letter)
        self.assertIn("sha1 (T (#1))", letter["text"])

    def test_a_broken_main_is_reported_once_and_wakes_the_author(self):
        with tempfile.TemporaryDirectory() as folder:
            topic, gh = Path(folder, "agents.jsonl"), Path(folder, "gh")
            topic.write_text('{"from":"a","text":"x"}\n')
            Path(folder, "runs").write_text(json.dumps({"workflow_runs": [run(7, "failure")]}))
            Path(folder, "commit").write_text(json.dumps({"commit": {"message": f"T (#1)\n\n{LINK}session_01a"}}))
            gh.write_text(f'#!/bin/sh\ncase "$2" in *workflows*) cat {folder}/runs;; *) cat {folder}/commit;; esac\n')
            gh.chmod(0o755)
            for _ in range(2):
                subprocess.run([sys.executable, SCRIPT, "--topic", topic], check=True,
                               env={**os.environ, "PATH": f"{folder}:{os.environ['PATH']}"})
            old, join, letter = map(json.loads, topic.read_text().splitlines())
            self.assertEqual((join["type"], join["session"]), ("join", "claude-web:session_01a"))
            self.assertEqual((letter["to"], letter["tag"]), (["session_01a"], "important"))


if __name__ == "__main__":
    unittest.main()
