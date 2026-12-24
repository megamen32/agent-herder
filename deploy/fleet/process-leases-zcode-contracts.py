"""Regression contracts for retired ZCode updates and retained profiles."""
import subprocess
import unittest
from pathlib import Path


class AdapterUpdateCliContract(unittest.TestCase):
    def test_zcode_update_is_rejected_by_cli(self):
        result = subprocess.run(["python3", str(Path(__file__).with_name("process-leases-candidate.py")),
                                 "build", "--adapter-update", "zcode"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn("invalid choice: 'zcode'", result.stderr)
        self.assertIn("'codex', 'opencode'", result.stderr)


class LegacyZcodeContract:
    def test_legacy_zcode_profile_is_retained(self):
        path = self.root / "profile-zcode.json"
        profile, raw = self.zcode_candidate.protected_profile(path)
        self.assertEqual(profile["owner"]["kind"], "zcode")
        self.assertEqual(raw, self.old_profiles[str(path)])
        self.assertEqual(self.zcode_candidate.adapter_source(self.base, "zcode"), "c" * 40)
        self.assertEqual(self.manifest["adapters"]["zcode"], self.base["adapters"]["zcode"])
        self.assertIn(str(path), self.new_selection["profiles"])
        self.assertNotIn("zcode", [row["kind"] for row in self.migration["profiles"]])
        self.check()
        self.assert_unchanged()


class NativeRebindContract:
    def test_later_ahap_build_can_only_rebind_an_already_native_browser(self):
        profile = self.zcode_candidate.read_json(self.paths["zai"])
        del profile["owner"]["ahap_script"]
        profile["owner"].update(executable=self.base["core"], ahap_env=self.env["zai"])
        self.save_profile(self.paths["zai"], profile)
        previous = self.root / "profile-opencode.json"
        opencode = self.zcode_candidate.read_json(previous)
        opencode.update(database=str(self.alias / "database"), gate=str(self.alias / "gate"))
        opencode["owner"]["ahap_env"] = {}
        opencode["owner"].pop("ahap_base_url")
        opencode["owner"]["ahap_script"] = self.base["adapters"]["opencode"]
        del self.old_profiles[str(previous)]
        path = self.alias / "opencode.json"
        self.zcode_candidate.create(path, b"")
        self.save_profile(path, opencode)
        self.seal_baseline()
        path = self.new / "fixture/herder_opencode_ahap"
        self.zcode_candidate.create(path, b"new OpenCode runner", 0o500)
        old = self.base["adapters"]["opencode"]
        self.migration_key = "adapter_migration"
        self.migration = self.zcode_candidate.stage_adapter_migration(self.base, self.manifest, self.selection,
            self.selector, self.new, self.source, {"opencode": {
                "previous_path": old, "previous_sha256": self.zcode_candidate.digest(old),
                "previous_source_commit": self.zcode_candidate.adapter_source(self.base, "opencode"), "path": str(path),
                "sha256": self.zcode_candidate.digest(path), "source_commit": self.source, "compiled_entrypoint_sha256": "e" * 64}},
            {"source_commit": self.source, "bundler_sha256": "f" * 64, "compile_argv": [["tsc"], ["tsc"]]})
        self.reseal()
        self.check()
        self.assertEqual([row["kind"] for row in self.migration["profiles"]], ["opencode", "zai"])
        self.assertTrue(all(Path(row["path"]).parent == self.alias for row in self.migration["profiles"]))
        self.assertIn(str(self.paths["chatgpt"]), self.new_selection["profiles"])
        self.migration["profiles"].pop()
        self.migration["schema"] = 1
        self.reseal()
        with self.assertRaisesRegex(ValueError, "required native browser core rebinds"):
            self.check()
