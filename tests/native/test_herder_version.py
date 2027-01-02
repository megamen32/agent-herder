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

    def test_history_parser_and_planner_use_captured_observations(self):
        merge_sha, join_sha, plain_sha = "a" * 40, "b" * 40, "c" * 40
        first_parent, branch_tip = "d" * 40, "e" * 40
        text = "\0".join((
            merge_sha, f"{first_parent} {branch_tip}",
            "Merge pull request #9 from org/integration", "integration body",
            join_sha, f"{first_parent} {branch_tip}", "Join #9", "",
            plain_sha, "", "fix: direct change", "direct body",
        ))
        records = herder_version.parse_history_log(text)
        self.assertEqual(records, [
            (merge_sha, (first_parent, branch_tip),
             "Merge pull request #9 from org/integration", "integration body"),
            (join_sha, (first_parent, branch_tip), "Join #9", ""),
            (plain_sha, (), "fix: direct change", "direct body"),
        ])
        integrations, joins = herder_version.history_requests(records)
        self.assertEqual(integrations, [(merge_sha, branch_tip, first_parent)])
        self.assertEqual(joins, [(join_sha, first_parent, branch_tip)])
        with self.assertRaises(ValueError):
            herder_version.parse_history_log(f"{plain_sha}\0incomplete")

    def test_history_rows_reduce_integration_and_join_observations(self):
        merge_sha, join_sha, plain_sha = "a" * 40, "b" * 40, "c" * 40
        parents = ("d" * 40, "e" * 40)
        integration_tip = ("f" * 40, (), "fix: integrated repair", "integration detail")
        join_tip = ("1" * 40, (), "feat: joined change", "joined detail")
        records = [
            (merge_sha, parents, "Merge pull request #9 from org/integration", "merge body"),
            (join_sha, parents, "Join #9", "join body"),
            (plain_sha, (), "fix: direct change", "direct body"),
        ]
        observation = (
            records,
            {merge_sha: ([integration_tip], {}, {})},
            {join_sha: ([join_tip], None)},
        )
        self.assertEqual(herder_version.history_rows(observation), [
            (integration_tip[0], integration_tip[2], integration_tip[3]),
            (join_sha, "Join #9", "feat: joined change\njoined detail"),
            (plain_sha, "fix: direct change", "direct body"),
        ])

    def test_history_rows_use_join_fallback_when_no_non_merge_tip_exists(self):
        join_sha = "a" * 40
        fallback = ("b" * 40, (), "repair fallback", "fallback detail")
        observation = (
            [(join_sha, ("c" * 40, "d" * 40), "Join #10", "join body")],
            {},
            {join_sha: ([], fallback)},
        )
        self.assertEqual(herder_version.history_rows(observation), [
            (join_sha, "Join #10", "repair fallback\nfallback detail"),
        ])

    def test_removed_ahap_field_is_red_without_a_new_major(self):
        old = {"initialize": {"result": {"properties": {"harness": {}, "capabilities": {}}}}}
        removed = {"initialize": {"result": {"properties": {"capabilities": {}}}}}
        added = {"initialize": {"result": {"properties": {"harness": {}, "capabilities": {}, "version": {}}}}}
        self.assertTrue(compat.same_major("0.1", "0.2"))
        self.assertFalse(compat.same_major("0.1", "1.0"))
        self.assertEqual(compat.removed_fields(old, removed),
                         ["removed /initialize/result/properties/harness"])
        self.assertEqual(compat.removed_fields(old, added), [])

    def test_unused_schema_definition_can_disappear_but_live_reference_cannot(self):
        old = {
            "$defs": {"Version": {"type": "string"}},
            "initialize": {"params": {"properties": {
                "ahapVersion": {"$ref": "#/$defs/Version"},
            }}},
        }
        widened = {
            "initialize": {"params": {"properties": {
                "ahapVersion": {"type": "string"},
            }}},
        }
        still_referenced = {
            "initialize": {"params": {"properties": {
                "ahapVersion": {"$ref": "#/$defs/Version"},
            }}},
        }
        self.assertEqual(compat.removed_fields(old, widened), [])
        self.assertEqual(compat.removed_fields(old, still_referenced),
                         ["removed /$defs/Version"])
