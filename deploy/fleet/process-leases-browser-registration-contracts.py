"""Protected fresh ChatGPT profile registration; isolated files, no browser or live account."""
import hashlib
import json
from pathlib import Path


class BezbrowserRegistrationContract:
    def test_fresh_chatgpt_registration_refuses_extension(self):
        self.browser_registration_fixture()
        self.binding.update(kind="chatgpt", instance="chatgpt-second")
        # An independent reviewed binding with the retired transport is refused.
        with self.assertRaisesRegex(ValueError, "retired ChatGPT extension"):
            self.stage_browser_registration(kind="chatgpt", instance="chatgpt-second")
        self.assertFalse(self.registration_output.exists())

    def test_fresh_chatgpt_registration_accepts_bezbrowser(self):
        self.browser_registration_fixture()
        self.binding.update(kind="chatgpt", instance="chatgpt-second")
        # This never opens a browser or starts a command; it validates an inert config.
        config = self.account_home / "bezbrowser.json"
        config.write_text(json.dumps({"browser_id": "synthetic-browser", "stdio_command": ["/bin/false"]}))
        config.chmod(0o600)
        self.binding["ahap_env"] = {"AHAP_BROWSER_TRANSPORT": "bezbrowser", "AHAP_BROWSER_ACCOUNT_SCOPE": "d" * 64,
                                    "AHAP_BEZBROWSER_CONFIG": str(config)}
        result = self.stage_browser_registration(kind="chatgpt", instance="chatgpt-second")
        selection = json.loads(Path(result["selector"]).read_text())
        self.assertEqual(selection["profiles"][:-1], self.selection["profiles"])
        receipt = json.loads((Path(result["selector"]).parent / "native-profile-migration.json").read_text())
        [row] = receipt["profiles"]
        self.assertNotIn("token_sha256", row)
        self.assertEqual(row["bezbrowser_config_sha256"], hashlib.sha256(config.read_bytes()).hexdigest())
        self.assertEqual(json.loads(Path(row["payload"]).read_text())["owner"]["ahap_env"], self.binding["ahap_env"])
        self.assertFalse(Path(row["path"]).exists())
        self.assert_unchanged()
        # A changed protected config is not the original reviewed registration.
        original = config.read_bytes()
        config.write_text(json.dumps({"browser_id": "different-synthetic-browser", "stdio_command": ["/bin/false"]}))
        candidate = self.registration_candidate
        selector = Path(result["selector"])
        with self.assertRaisesRegex(ValueError, "exact reviewed browser registration"):
            candidate.check_candidate(selector, selector.parent / "fixture/launch-v1-core.py")
        config.write_bytes(original)
        candidate.check_candidate(selector, selector.parent / "fixture/launch-v1-core.py")
        self.assert_unchanged()

    def test_old_chatgpt_extension_profile_can_migrate_to_bezbrowser(self):
        path = self.paths["chatgpt"]
        old = json.loads(path.read_text())
        old["owner"].pop("ahap_script")
        scope = self.env["chatgpt"]["AHAP_BROWSER_ACCOUNT_SCOPE"]
        old["owner"].update(executable=self.base["core"], ahap_env=self.herder_extension(scope))
        self.save_profile(path, old)
        self.seal_baseline()
        config = self.reviewed / "bezbrowser-local.json"
        config.write_text(json.dumps({"browser_id": "synthetic-browser", "stdio_command": ["/bin/false"]}))
        config.chmod(0o600)
        env = {"AHAP_BROWSER_TRANSPORT": "bezbrowser", "AHAP_BROWSER_ACCOUNT_SCOPE": scope, "AHAP_BEZBROWSER_CONFIG": str(config)}
        self.pin("chatgpt", ahap_env=env)
        _, rows = self.plan(["chatgpt"], {"chatgpt": self.pins["chatgpt"]})
        new = json.loads(rows[0][1])
        self.assertEqual(new, {**old, "owner": {**old["owner"], "executable": self.manifest["core"], "ahap_env": env}})
