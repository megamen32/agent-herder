import unittest

from account_guard import effective_cwd, inside, refusal, refused, repo_name, session_key, topic

MODELS = {
    "accountPlaces": {"gpt/one": ["codex-local"], "gpt/two": ["oc/pool"]},
    "projects": {
        "films": {"onlyAccounts": ["gpt/two"], "folder": "/srv/movies", "parts": ["film_tools"]},
        "free": {"folder": "/srv/free"},
        "no-claude": {"onlyAccounts": ["claude/own"]},
    },
}


class Guard(unittest.TestCase):
    def test_repo_name_reads_every_remote_form(self):
        for url in ("git@github.com:o/Films.git\n", "https://github.com/o/Films", "https://t@github.com/o/Films.git/"):
            self.assertEqual(repo_name(url), "Films")
        self.assertEqual(repo_name(""), "")

    def test_inside_needs_a_whole_folder_name(self):
        self.assertTrue(inside("/a/b/c", "/a/b"))
        self.assertTrue(inside("/a/b", "/a/b"))
        self.assertFalse(inside("/a/bc", "/a/b"))

    def test_topic_is_the_name_herder_uses(self):
        self.assertEqual(topic("Film Tools!"), "film-tools")

    def test_a_project_is_refused_by_folder_name_part_or_repository(self):
        cases = [
            ("/w/x", "git@github.com:o/Films.git", True),
            ("/w/x", "git@github.com:o/Film_Tools.git", True),
            ("/w/films/deep", "", True),
            ("/srv/movies/a", "", True),
            ("/srv/movies-2", "", False),
            ("/srv/free", "", False),
            ("/w/no-claude", "", False),
            ("/", "", False),
        ]
        for cwd, remote, expected in cases:
            self.assertEqual(refused(MODELS, "codex-local", cwd, remote) is not None, expected, cwd)
        self.assertIsNone(refused(MODELS, "unknown", "/w/films", ""))
        self.assertIsNone(refused({}, "codex-local", "/w/films", ""))

    def test_the_refusal_names_the_way_out(self):
        text = refusal(*refused(MODELS, "codex-local", "/w/films", ""))
        for part in ("films", "gpt/two", "gpt/one", "OpenCode"):
            self.assertIn(part, text)


    def test_cwd_isolated_per_session_and_command_updates_prompt(self):
        from tempfile import TemporaryDirectory

        with TemporaryDirectory() as root:
            first = {"session_id": "one"}
            second = {"session_id": "two"}
            self.assertEqual(session_key(first), "one")
            self.assertEqual(effective_cwd(root, "one", "/safe", update=True), "/safe")
            self.assertEqual(effective_cwd(root, "two", "/other", update=True), "/other")
            self.assertEqual(effective_cwd(root, "one", "/stale-prompt-cwd", update=False), "/safe")
            self.assertEqual(effective_cwd(root, "two", "/stale-prompt-cwd", update=False), "/other")
            self.assertEqual(effective_cwd(root, "three", "/new", update=False), "/new")




if __name__ == "__main__":
    unittest.main()
