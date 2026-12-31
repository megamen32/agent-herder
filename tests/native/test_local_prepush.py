"""External worker CLI test using synthetic Git and fake push/status transports."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).parents[2] / "scripts/local-prepush.py"
GIT = shutil.which("git")

class LocalPrepushTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.repo = self.root / "repository"
        self.repo.mkdir()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.log = self.root / "calls"
        self.env = dict(os.environ, PATH=str(self.bin)+os.pathsep+os.environ["PATH"],
                        FAKE_LOG=str(self.log), CHECK_MODE="pass")
        self.git("init", "-q")
        self.git("config", "user.email", "test@example.invalid")
        self.git("config", "user.name", "Test")
        self.git("remote", "add", "origin", "https://github.com/acme/demo.git")
        config = {"default": [sys.executable, "check.py", "default"],
                  "rules": [{"paths": ["src/*"], "argv": [sys.executable, "check.py", "src"]}]}
        (self.repo / ".herder-prepush.json").write_text(json.dumps(config))
        (self.repo / "check.py").write_text(
            "import os,sys,pathlib,subprocess\n"
            "with open(os.environ['FAKE_LOG'],'a') as f: f.write('check '+sys.argv[1]+'\\n')\n"
            "mode=os.environ['CHECK_MODE']\n"
            "if mode=='dirty': pathlib.Path('src/item').write_text('unexpected')\n"
            "if mode=='move': subprocess.run(['git','commit','--allow-empty','-qm','moved'],check=True)\n"
            "sys.exit({'pass':0,'fail':1,'unavailable':125,'dirty':0,'move':0,'unknown':124}[mode])\n")
        (self.repo / "src").mkdir()
        (self.repo / "src/item").write_text("before")
        self.git("add", ".")
        self.git("commit", "-qm", "base")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        (self.repo / "src/item").write_text("after")
        self.git("add", ".")
        self.git("commit", "-qm", "change")
        self.sha = self.git("rev-parse", "HEAD").strip()
        self.fake("git", f"""import os,sys
if sys.argv[1]=='push':
    with open(os.environ['FAKE_LOG'],'a') as f: f.write('push '+' '.join(sys.argv[2:])+'\\n')
    sys.exit(0)
os.execv({GIT!r}, [{GIT!r}]+sys.argv[1:])
""")
        self.fake("gh", """import os,sys
with open(os.environ['FAKE_LOG'],'a') as f: f.write('gh '+' '.join(sys.argv[1:])+'\\n')
""")

    def git(self, *args):
        return subprocess.check_output([GIT, *args], cwd=self.repo, text=True)

    def fake(self, name, content):
        path = self.bin / name
        path.write_text("#!"+sys.executable+"\n"+content)
        path.chmod(0o755)

    def run_cli(self, mode="pass", branch="work/test"):
        run = subprocess.run([sys.executable, str(SCRIPT), "--repo", "acme/demo",
                              "--branch", branch], cwd=self.repo,
                             env=dict(self.env, CHECK_MODE=mode), capture_output=True, text=True)
        return run.returncode, self.log.read_text().splitlines() if self.log.exists() else []

    def test_exact_sha_pass(self):
        code, calls = self.run_cli()
        self.assertEqual(code, 0)
        self.assertEqual(calls[0], "check src")
        self.assertEqual(calls[1], f"push origin {self.sha}:refs/heads/work/test")
        self.assertIn(f"statuses/{self.sha}", calls[2])
        self.assertIn("state=success", calls[2])

    def test_failed_never_pushes(self):
        code, calls = self.run_cli("fail")
        self.assertNotEqual(code, 0)
        self.assertEqual(calls, ["check src"])

    def test_explicit_unavailable_is_not_green(self):
        code, calls = self.run_cli("unavailable")
        self.assertEqual(code, 0)
        self.assertEqual(calls[1], f"push origin {self.sha}:refs/heads/work/test")
        self.assertIn(f"statuses/{self.sha}", calls[2])
        self.assertIn("state=error", calls[2])
        self.assertIn("NOT_CHECKED", calls[2])
        self.assertNotIn("state=success", calls[2])

    def replace_base_config(self, config):
        (self.repo / ".herder-prepush.json").write_text(json.dumps(config))
        self.git("add", ".herder-prepush.json")
        self.git("commit", "-qm", "trusted config")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        (self.repo / "src/item").write_text(self.git("rev-parse", "HEAD"))
        self.git("add", ".")
        self.git("commit", "-qm", "new change")
        self.sha = self.git("rev-parse", "HEAD").strip()

    def test_missing_toolchain_and_no_space_are_not_checked(self):
        for config in ({"default":["unlikely-missing-toolchain-prepush-fixture"]},
                       {"default":[sys.executable, "check.py", "default"],
                        "min_free_bytes":2**80}):
            with self.subTest(config=config):
                self.replace_base_config(config)
                if self.log.exists():
                    self.log.unlink()
                code, calls = self.run_cli()
                self.assertEqual(code, 0)
                self.assertEqual(calls[0], f"push origin {self.sha}:refs/heads/work/test")
                self.assertIn("state=error", calls[1])
                self.assertIn("NOT_CHECKED", calls[1])

    def test_pr_cannot_replace_default_branch_check_configuration(self):
        (self.repo / ".herder-prepush.json").write_text(
            json.dumps({"default":["unlikely-missing-toolchain-prepush-fixture"]}))
        self.git("add", ".herder-prepush.json")
        self.git("commit", "-qm", "untrusted config")
        self.sha = self.git("rev-parse", "HEAD").strip()
        code, calls = self.run_cli()
        self.assertEqual(code, 0)
        self.assertEqual(calls[:2], ["check default", "check src"])
        self.assertIn("state=success", calls[-1])

    def test_different_clean_commit_and_unknown_result_never_push(self):
        for mode in ("unknown", "move"):
            if self.log.exists():
                self.log.unlink()
            code, calls = self.run_cli(mode)
            self.assertNotEqual(code, 0)
            self.assertEqual(calls, ["check src"])

    def test_check_changed_tree_never_pushes(self):
        code, calls = self.run_cli("dirty")
        self.assertNotEqual(code, 0)
        self.assertEqual(calls, ["check src"])

    def test_dirty_and_protected_refs_never_run(self):
        code, calls = self.run_cli(branch="main")
        self.assertNotEqual(code, 0)
        self.assertEqual(calls, [])
        (self.repo / "src/item").write_text("dirty")
        code, calls = self.run_cli()
        self.assertNotEqual(code, 0)
        self.assertEqual(calls, [])

if __name__ == "__main__":
    unittest.main()

