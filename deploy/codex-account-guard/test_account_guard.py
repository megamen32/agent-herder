import json
import unittest
from pathlib import Path

from account_guard import blocked, inside, refusal, repo_name

RULES = json.loads(Path(__file__).with_name("projects.json").read_text())


class Guard(unittest.TestCase):
    def test_repo_name_reads_every_remote_form(self):
        for url in ("git@github.com:o/TelegramAuto.git\n", "https://github.com/o/telegramauto",
                    "https://t@github.com/o/TelegramAuto.git/"):
            self.assertEqual(repo_name(url), "telegramauto")
        self.assertEqual(repo_name(""), "")

    def test_inside_needs_a_whole_folder_name(self):
        self.assertTrue(inside("/a/b/c", "/a/b"))
        self.assertTrue(inside("/a/b", "/a/b"))
        self.assertFalse(inside("/a/bc", "/a/b"))

    def test_named_projects_are_refused_by_repository_or_folder(self):
        cases = [
            ("/w/x", "git@github.com:o/video_watching.git", "video_watching"),
            ("/w/x", "git@github.com:o/AutoTelegramViews.git", "TelegramAuto"),
            ("/w/x", "git@github.com:o/TG_Commentator.git", "TelegramAuto"),
            ("/home/roomhacker/PycharmProjects/account-broker/tg-session-host", "", "account-broker"),
            ("/home/roomhacker/agents-projects/auto-gram/autogram", "", "autogram"),
            ("/home/roomhacker/agents-projects/agent-herder", "git@github.com:o/agent-herder.git", None),
            ("/home/roomhacker", "", None),
        ]
        for cwd, remote, expected in cases:
            self.assertEqual(blocked(RULES, cwd, remote), expected, cwd)

    def test_the_refusal_names_the_way_out(self):
        self.assertIn("OpenCode", refusal("autogram"))
        self.assertIn("pro100", refusal("autogram"))


if __name__ == "__main__":
    unittest.main()
