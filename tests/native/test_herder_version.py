import importlib.util
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import herder_version

compat_path = Path(__file__).with_name("released_compatibility.py")
spec = importlib.util.spec_from_file_location("released_compatibility", compat_path)
compat = importlib.util.module_from_spec(spec)
spec.loader.exec_module(compat)


class VersionTests(unittest.TestCase):
    def test_build_numbers_and_tags_share_a_package_version(self):
        sha = "a" * 40
        self.assertEqual(herder_version.build_version("0.3.0", sha, 3472),
                         f"0.3.0-dev.3472+{sha}")
        self.assertEqual(herder_version.build_version("0.3.0", sha, 0, "v0.3.0-rc.2"),
                         "0.3.0-rc.2")
        for tag in ("v0.3.1", "v0.3.0-rc.0", "latest"):
            with self.assertRaises(ValueError):
                herder_version.build_version("0.3.0", sha, 1, tag)

    def test_patch_notices_refuse_new_or_breaking_changes(self):
        rows = herder_version.changes([
            ("a" * 40, "Merge pull request #2 from dev/fix", "fix: repair the door"),
            ("b" * 40, "Join #3", "feat: show the build"),
            ("c" * 40, "fix(wire)!: rename host (#4)", ""),
        ], "https://example.invalid/repo")
        self.assertEqual([r[0] for r in rows], ["Repaired", "New", "Breaking"])
        self.assertIn("/pull/3", herder_version.render("0.3.1", rows))
        self.assertTrue(herder_version.patch_update("v0.3.0", "v0.3.1"))
        self.assertFalse(herder_version.patch_update("v0.3.0", "v0.4.0"))
        with self.assertRaisesRegex(ValueError, "patch release"):
            herder_version.render("0.3.1", rows, repairs_only=True)
        self.assertIn("### Repaired", herder_version.render("0.3.1", rows[:1], repairs_only=True))

    def test_removed_ahap_field_is_red_without_a_new_major(self):
        old = {"initialize": {"result": {"properties": {"harness": {}, "capabilities": {}}}}}
        removed = {"initialize": {"result": {"properties": {"capabilities": {}}}}}
        added = {"initialize": {"result": {"properties": {"harness": {}, "capabilities": {}, "version": {}}}}}
        self.assertTrue(compat.same_major("0.1", "0.2"))
        self.assertFalse(compat.same_major("0.1", "1.0"))
        self.assertEqual(compat.removed_fields(old, removed),
                         ["removed /initialize/result/properties/harness"])
        self.assertEqual(compat.removed_fields(old, added), [])
