"""Version, release notes, and compatibility decisions without a Rust build."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from compatibility_contract import incompatibilities
from herder_version import (
    Commit, Note, apply_pr_titles, build_version, core_version, notes_from, patch_error, promotion_tag,
    read_log, render, section,
)
from release_channel import last_numbered

SHA = "0123456789ab" + "0" * 28


class Versions(unittest.TestCase):
    def test_same_commit_gets_one_version_and_stable_keeps_the_core(self):
        manifest = '[package]\nname = "herder"\nversion = "0.3.0"\n[other]\nversion = "9.0.0"'
        core = core_version(manifest)
        dev = build_version(core, 3472, SHA)
        self.assertEqual(dev, "0.3.0-dev.3472+g0123456789ab")
        self.assertEqual(promotion_tag(dev, SHA), "v0.3.0")
        self.assertIsNone(promotion_tag(dev, "b" * 40))
        self.assertEqual(build_version(core, tag="v0.3.0-rc.2"), "0.3.0-rc.2")
        self.assertEqual(build_version(core, tag="v0.3.0"), "0.3.0")
        with self.assertRaisesRegex(ValueError, "expected v0.3.0"):
            build_version(core, tag="v0.2.0")
        with self.assertRaises(ValueError):
            build_version(core, 0, SHA)
        with self.assertRaises(ValueError):
            core_version('[package]\nversion = "0.03.0"')

    def test_baseline_has_semver_order_and_ignores_dev(self):
        tags = ["dev", "v0.2.0", "v0.3.0-rc.9", "v0.3.0-rc.10"]
        self.assertEqual(last_numbered(tags), "v0.3.0-rc.10")
        self.assertEqual(last_numbered(tags, stable_only=True), "v0.2.0")
        self.assertEqual(last_numbered(tags, before="v0.3.0-rc.10"), "v0.3.0-rc.9")


class Notes(unittest.TestCase):
    def test_integration_has_the_merged_prs_not_an_integration_heading(self):
        rows = [
            Commit("after", ("marker", "fix"), "Merge pull request #7 from repo/fix", "\nFix the door\n"),
            Commit("marker", ("batch",), "Herder integration CI v1 {group:[]}"),
            Commit("batch", ("base", "join"), "Merge pull request #6 from repo/integration"),
            Commit("join", ("previous", "breaking"), "Join #5"),
            Commit("previous", ("base",), "feat: add fleet card (#4)"),
            Commit("breaking", ("base",), "change wire", "BREAKING CHANGE: no legacy wire"),
            Commit("fix", ("batch",), "fix: replace wrong key"),
        ]
        payload = "".join("\x1f".join([c.sha, " ".join(c.parents), c.subject, c.body]) + "\0\n" for c in rows)
        notes = notes_from(read_log(payload), "after")
        self.assertEqual({note.pr: section(note) for note in notes}, {"4": "New and changed", "5": "Breaking", "7": "Repairs"})
        text = render("0.3.0-dev.2", notes, "base", "https://example.test/repo")
        self.assertIn("### Repairs\n\n- Fix the door ([#7](https://example.test/repo/pull/7))", text)
        self.assertNotIn("/pull/6", text)
        self.assertNotIn("replace wrong key", text)
        named = apply_pr_titles(notes, {"4": "Set up the fleet versions", "5": "Change the wire"})
        self.assertEqual(next(note.title for note in named if note.pr == "4"), "Set up the fleet versions")
        self.assertEqual(section(next(note for note in named if note.pr == "5")), "Breaking")

    def test_patch_contains_only_repairs_and_is_based_on_previous_release(self):
        repair = Note(SHA, "Fix the adapter", "42")
        feature = Note(SHA, "feat: new setting", "43")
        breaking = Note(SHA, "fix(wire)!: remove field", "44")
        self.assertIsNone(patch_error("v0.3.1", "v0.3.0", [repair], True))
        self.assertIn("#43", patch_error("v0.3.1", "v0.3.0", [repair, feature], True))
        self.assertIn("#44", patch_error("v0.3.1", "v0.3.0", [breaking], True))
        self.assertTrue(patch_error("v0.3.1", "v0.3.0", [repair], False))
        self.assertTrue(patch_error("v0.3.2", "v0.3.0", [repair], True))
        self.assertIsNone(patch_error("v0.4.0", "v0.3.0", [feature], True))


def contract(version):
    obj = {"type": "object", "properties": {"harness": {"type": "string"}}, "required": ["harness"]}
    return {"ahapVersion": version, "initialize": {"params": obj, "result": deepcopy(obj)},
            "shutdown": {"params": {}, "result": {"type": "null"}}, "event": {}, "error": {},
            "errorCodes": {"adapter": -32000}, "methods": {}}


class Contract(unittest.TestCase):
    def test_boolean_json_schema_is_supported(self):
        old = contract("0.1")
        new = contract("0.1")
        old["initialize"]["params"]["properties"]["anything"] = True
        new["initialize"]["params"]["properties"]["anything"] = True
        self.assertEqual(incompatibilities(old, new), [])

    def test_additive_minor_is_green_field_removal_is_red_until_a_major_bump(self):
        old = contract("0.1")
        new = contract("0.2")
        new["initialize"]["result"]["properties"]["protocolVersion"] = {"type": "string"}
        self.assertEqual(incompatibilities(old, new), [])
        new["initialize"]["result"]["properties"].pop("harness")
        self.assertIn("initialize.result.harness: field removed", incompatibilities(old, new))
        new["ahapVersion"] = "1.0"
        self.assertEqual(incompatibilities(old, new), [])

    def test_nullable_released_result_is_one_branch_in_a_capability_union(self):
        old = contract("0.1")
        new = contract("0.2")
        old["event"] = {"type": ["object", "null"], "properties": {"id": {"type": "string"}}}
        new["event"] = {"anyOf": [{"$ref": "#/$defs/Event"}, {"type": "array"}, {"type": "null"}],
                        "$defs": {"Event": {"type": "object", "properties": {"id": {"type": "string"}}}}}
        self.assertEqual(incompatibilities(old, new), [])
