import importlib.util
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("web_static_build", ROOT / "deploy/fleet/web_static_build.py")
w = importlib.util.module_from_spec(spec)
spec.loader.exec_module(w)
SHA = "a" * 40


class Decide(unittest.TestCase):
    def test_current_static_is_skipped(self):
        self.assertEqual(w.decide(built_sha=SHA, target_sha=SHA, source_sha=SHA)["action"], "skip")

    def test_stale_static_builds_when_source_matches(self):
        self.assertEqual(w.decide(built_sha="b" * 40, target_sha=SHA, source_sha=SHA)["action"], "build")
        self.assertEqual(w.decide(built_sha=None, target_sha=SHA, source_sha=SHA)["action"], "build")

    def test_source_at_another_sha_warns_instead_of_building(self):
        plan = w.decide(built_sha=None, target_sha=SHA, source_sha="c" * 40)
        self.assertEqual(plan["action"], "skip")
        self.assertIn("warning", plan)

    def test_install_only_when_deps_missing_or_older_than_lock(self):
        self.assertTrue(w.needs_install(has_modules=False, lock_mtime=1, modules_mtime=None))
        self.assertTrue(w.needs_install(has_modules=True, lock_mtime=5, modules_mtime=1))
        self.assertFalse(w.needs_install(has_modules=True, lock_mtime=1, modules_mtime=5))


class Build(unittest.TestCase):
    def setup(self, tmp):
        root, web = Path(tmp) / "src", Path(tmp) / "dist" / "web-static"
        (root / "node_modules").mkdir(parents=True)
        (root / "node_modules" / ".package-lock.json").write_text("{}")
        (root / "package-lock.json").write_text("{}")
        (web).mkdir(parents=True)
        (web / "index.html").write_text("old")
        return root, web

    def runner(self, root, *, fail=False):
        def run(cmd, **kw):
            if cmd[0] == "git":
                return Mock(returncode=0, stdout=SHA + "\n")
            if cmd[0] == "npx":
                if fail:
                    raise subprocess.CalledProcessError(1, cmd)
                out = Path(cmd[cmd.index("--outDir") + 1])
                out.mkdir(parents=True)
                (out / "index.html").write_text("new")
            return Mock(returncode=0, stdout="")
        return run

    def test_build_swaps_in_new_static_and_keeps_backup_and_stamp(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, web = self.setup(tmp)
            result = w.build_web_static(root, web, SHA, run=self.runner(root), now=lambda: 0)
            self.assertEqual(result["state"], "built")
            self.assertEqual((web / "index.html").read_text(), "new")
            self.assertEqual(w.read_stamp(web), SHA)
            self.assertEqual((Path(result["backup"]) / "index.html").read_text(), "old")

    def test_failed_build_is_a_warning_and_leaves_old_static(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, web = self.setup(tmp)
            result = w.build_web_static(root, web, SHA, run=self.runner(root, fail=True))
            self.assertEqual(result["state"], "warning")
            self.assertEqual((web / "index.html").read_text(), "old")

    def test_current_stamp_skips_without_building(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, web = self.setup(tmp)
            (web / w.STAMP).write_text(SHA)
            result = w.build_web_static(root, web, SHA, run=self.runner(root, fail=True))
            self.assertEqual(result["state"], "skipped")


class Attach(unittest.TestCase):
    def args(self, **kw):
        from argparse import Namespace
        return Namespace(rollback=False, same_revision_config=False, sha=SHA, web_root=Path("/nonexistent/web-static"), **kw)

    def test_rollback_and_incomplete_results_are_untouched(self):
        from argparse import Namespace
        rollback = Namespace(rollback=True, same_revision_config=False, sha=SHA, web_root=Path("/x"))
        self.assertEqual(w.attach({"state": "completed"}, rollback, Path("/x")), {"state": "completed"})
        self.assertEqual(w.attach({"state": "failed"}, self.args(), Path("/x")), {"state": "failed"})


if __name__ == "__main__":
    unittest.main()
