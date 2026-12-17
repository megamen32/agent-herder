import os
import runpy
import tempfile
import unittest
from pathlib import Path

switch = runpy.run_path(str(Path(__file__).with_name("dev-ui-switch.py")))["switch"]
OLD, NEW, BAD = ("a" * 40, "b" * 40, "c" * 40)


class DevUiSwitchTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.root.chmod(0o755)
        self.stage(OLD, "index-aaaa0000.js", "old")
        self.stage(NEW, "index-bbbb0000.js", "new")

    def stage(self, sha, name, content):
        assets = self.root / sha / "assets"
        assets.mkdir(parents=True)
        for directory in (assets.parent, assets):
            directory.chmod(0o755)
        for path, data in ((assets.parent / "index.html", f'<script src="/assets/{name}"></script>{content}'), (assets / name, content)):
            path.write_text(data)
            path.chmod(0o644)
        return assets / name

    def initialize(self):
        switch(self.root, OLD, initialize=True)

    def test_promote_and_rollback_preserve_assets(self):
        self.initialize()
        self.assertEqual(switch(self.root, NEW, OLD), OLD)
        self.assertIn("index-bbbb0000.js", (self.root / "current" / "index.html").read_text())
        retained = self.root / "retained" / "assets"
        self.assertEqual((retained / "index-aaaa0000.js").read_text(), "old")
        self.assertEqual((retained / "index-bbbb0000.js").read_text(), "new")
        self.assertEqual(switch(self.root, OLD, NEW), NEW)
        self.assertEqual(os.readlink(self.root / "current"), OLD)

    def test_expected_sha_prevents_stale_switch(self):
        self.initialize()
        with self.assertRaisesRegex(ValueError, "expected"):
            switch(self.root, NEW, BAD)
        self.assertEqual(os.readlink(self.root / "current"), OLD)

    def test_collision_prevents_switch(self):
        self.initialize()
        self.stage(BAD, "index-aaaa0000.js", "collision")
        with self.assertRaisesRegex(ValueError, "collision"):
            switch(self.root, BAD, OLD)
        self.assertEqual(os.readlink(self.root / "current"), OLD)

    def test_symlink_in_bundle_rejected(self):
        self.initialize()
        asset = self.root / NEW / "assets" / "index-bbbb0000.js"
        asset.unlink()
        asset.symlink_to(self.root / OLD / "index.html")
        with self.assertRaisesRegex(ValueError, "unsafe"):
            switch(self.root, NEW, OLD)
        self.assertEqual(os.readlink(self.root / "current"), OLD)

    def test_missing_entrypoint_leaves_previous_active(self):
        self.initialize()
        (self.root / NEW / "assets" / "index-bbbb0000.js").unlink()
        with self.assertRaises(FileNotFoundError):
            switch(self.root, NEW, OLD)
        self.assertEqual(os.readlink(self.root / "current"), OLD)

    def test_malformed_sha_and_missing_release_rejected(self):
        self.initialize()
        for revision, error in (("../outside", ValueError), (BAD, FileNotFoundError)):
            with self.assertRaises(error):
                switch(self.root, revision, OLD)
            self.assertEqual(os.readlink(self.root / "current"), OLD)


if __name__ == "__main__":
    unittest.main()
