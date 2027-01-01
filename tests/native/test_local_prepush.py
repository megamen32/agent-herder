"""External worker CLI test using synthetic Git and fake push/status transports."""
import importlib.util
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
spec = importlib.util.spec_from_file_location("local_prepush", SCRIPT)
prepush = importlib.util.module_from_spec(spec)
spec.loader.exec_module(prepush)


class SelectionTest(unittest.TestCase):
    def test_select_deduplicates_and_only_falls_back_for_unmatched_paths(self):
        config = {"default": ["fallback"],
                  "rules": [{"paths": ["crates/alpha/*"], "argv": ["alpha"]},
                            {"paths": ["crates/beta/*"], "argv": ["beta"]},
                            {"paths": ["*/Cargo.toml"], "argv": ["manifests"]}]}
        self.assertEqual(prepush.select(config, ["crates/alpha/src/lib.rs", "crates/alpha/Cargo.toml",
                                                 "docs/guide.md"]), [["alpha"], ["manifests"], ["fallback"]])
        self.assertEqual(prepush.select(config, []), [["fallback"]])

    def test_only_confirmed_unavailability_defers_a_check(self):
        for code, expected in ((None, "NOT_CHECKED"), (75, "NOT_CHECKED"), (125, "NOT_CHECKED"),
                               (0, "PASSED"), (1, "FAILED"), (124, "FAILED")):
            with self.subTest(code=code):
                self.assertEqual(prepush.check_outcome(code), expected)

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
                        FAKE_LOG=str(self.log), CHECK_MODE="pass",
                        FAKE_REF=str(self.root / "remote-ref"), FAKE_STATUS=str(self.root / "status"))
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
            "sys.exit({'pass':0,'fail':1,'unavailable':125,'dirty':0,'move':0,'unknown':124,'lease':75}[mode])\n")
        (self.repo / "src").mkdir()
        (self.repo / "src/item").write_text("before")
        self.git("add", ".")
        self.git("commit", "-qm", "base")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        (self.repo / "src/item").write_text("after")
        self.git("add", ".")
        self.git("commit", "-qm", "change")
        self.sha = self.git("rev-parse", "HEAD").strip()
        self.fake("git", f"""import os,sys,pathlib
ref = pathlib.Path(os.environ['FAKE_REF'])
if sys.argv[1] == 'fetch': sys.exit(0)
if sys.argv[1] == 'ls-remote':
    if ref.exists(): print(ref.read_text()+'\\t'+sys.argv[-1])
    sys.exit(0)
if sys.argv[1]=='push':
    with open(os.environ['FAKE_LOG'],'a') as f: f.write('push '+' '.join(sys.argv[2:])+'\\n')
    ref.write_text(sys.argv[-1].split(':')[0])
    sys.exit(1 if os.environ.get('LOSE_PUSH_REPLY') else 0)
os.execv({GIT!r}, [{GIT!r}]+sys.argv[1:])
""")
        self.fake("gh", """import json,os,sys,pathlib
status = pathlib.Path(os.environ['FAKE_STATUS'])
if '/commits/' in sys.argv[2]:
    print(json.dumps({'sha':sys.argv[2].split('/')[-2],
                      'statuses':[json.loads(status.read_text())] if status.exists() else []}))
else:
    with open(os.environ['FAKE_LOG'],'a') as f: f.write('gh '+' '.join(sys.argv[1:])+'\\n')
    status.write_text(json.dumps(dict(arg.split('=',1) for arg in sys.argv[3:] if '=' in arg)))
    sys.exit(1 if os.environ.get('LOSE_STATUS_REPLY') else 0)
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

    def test_reconciles_lost_replies_and_does_not_duplicate_receipt(self):
        self.env.update(LOSE_PUSH_REPLY="1", LOSE_STATUS_REPLY="1")
        self.assertEqual(self.run_cli()[0], 0)
        code, calls = self.run_cli()
        self.assertEqual(code, 0)
        self.assertEqual(sum(call.startswith("push ") for call in calls), 1)
        self.assertEqual(sum(call.startswith("gh ") for call in calls), 1)

    def test_recheck_failure_revokes_not_checked_receipt_for_already_pushed_sha(self):
        self.assertEqual(self.run_cli("lease")[0], 0)
        code, calls = self.run_cli("fail")
        self.assertNotEqual(code, 0)
        self.assertEqual(sum(call.startswith("push ") for call in calls), 1)
        self.assertIn("state=failure", calls[-1])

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

