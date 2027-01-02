"""Exercise the platform selector CLI with an actual standing-batch Git history."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SELECTOR = Path(__file__).resolve().parents[2] / "scripts/platform-ci-needed.py"
MARKER = "Herder integration CI v1\n"
ARM = "aarch64-apple-darwin"
INTEL = "x86_64-apple-darwin"


class IntegrationMacSelection(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.repo = Path(self.temp.name)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.test")
        self.write("docs/guide.md", "original\n")
        self.git("add", ".")
        self.git("commit", "-qm", "main")
        self.base = self.git("rev-parse", "HEAD")
        self.git("update-ref", "refs/remotes/origin/main", self.base)

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.repo, text=True).strip()

    def write(self, name, value):
        path = self.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value, encoding="utf-8")

    def batch(self, name, text, *, marker=True, base=None, malformed=False, incomplete=False):
        self.git("checkout", "-q", "--detach", self.base)
        self.write(name, text)
        self.git("add", ".")
        self.git("commit", "-qm", "member")
        if malformed:
            body = MARKER + "{invalid"
        elif incomplete:
            body = MARKER + json.dumps({"base": self.base})
        elif marker:
            body = MARKER + json.dumps({
                "base": base or self.base, "group": [[1, self.git("rev-parse", "HEAD")]],
                "rest": [], "probe": None, "urgent": False, "failure_url": None, "unchecked": [],
            })
        else:
            body = "not an integration manifest"
        self.git("commit", "-q", "--allow-empty", "-m", body)
        return self.git("rev-parse", "HEAD")

    def select(self, head, *, ref="refs/heads/integration", event="push", payload_ref=None):
        event_file = self.repo / ".git/event.json"
        event_file.write_text(json.dumps({"ref": payload_ref or ref, "after": head, "before": self.base}))
        env = dict(os.environ, GITHUB_EVENT_PATH=str(event_file), GITHUB_EVENT_NAME=event, GITHUB_REF=ref)
        result = subprocess.run([sys.executable, str(SELECTOR)], cwd=self.repo, env=env,
                                capture_output=True, text=True, check=True)
        outputs = dict(line.split("=", 1) for line in result.stdout.splitlines())
        return (outputs["macos"], outputs["herder"], outputs["watch"], outputs["archive"],
                [row["target"] for row in json.loads(outputs["targets"])])

    def test_documentation_and_unrelated_linux_changes_need_no_mac_job(self):
        for name, text in [("docs/guide.md", "macOS release notes\n"),
                           ("src/web-ui/fixture.tsx", "const n = 2;\n")]:
            with self.subTest(name=name):
                head = self.batch(name, text)
                self.assertEqual(self.select(head), ("false", "false", "false", "false", [ARM]))

    def test_native_change_gets_only_affected_architectures_even_if_main_moved(self):
        head = self.batch("crates/herder/src/process/darwin/fixture.rs", "fn launchd() {}\n")
        self.assertEqual(self.select(head), ("true", "true", "false", "false", [ARM]))
        head = self.batch("crates/load-watch/src/macos.rs", "fn intel_macos() {}\n")
        self.git("update-ref", "refs/remotes/origin/main", head)
        self.assertEqual(self.select(head), ("true", "false", "true", "false", [ARM, INTEL]))

    def test_missing_invalid_or_mismatched_provenance_keeps_full_checks(self):
        for marker, base in [(False, None), (True, "f" * 40)]:
            with self.subTest(marker=marker, base=base):
                head = self.batch("docs/guide.md", "changed\n", marker=marker, base=base)
                self.assertEqual(self.select(head), ("true", "true", "true", "false", [ARM, INTEL]))
        malformed = self.batch("docs/guide.md", "changed\n", malformed=True)
        self.assertEqual(self.select(malformed), ("true", "true", "true", "false", [ARM, INTEL]))
        incomplete = self.batch("docs/guide.md", "changed\n", incomplete=True)
        self.assertEqual(self.select(incomplete), ("true", "true", "true", "false", [ARM, INTEL]))
        # A valid commit ID that is not part of this candidate or main is not a base.
        unrelated = self.batch("docs/other.md", "unrelated\n")
        unrelated_base = self.batch("docs/guide.md", "changed\n", base=unrelated)
        self.assertEqual(self.select(unrelated_base), ("true", "true", "true", "false", [ARM, INTEL]))
        head = self.batch("docs/guide.md", "changed again\n")
        self.assertNotEqual(head, self.base)
        self.assertEqual(self.select(head, payload_ref="refs/heads/unrelated"), ("true", "true", "true", "true", [ARM, INTEL]))
        self.assertEqual(self.select(self.base), ("true", "true", "true", "false", [ARM, INTEL]))

    def test_main_and_release_remain_full_archive_builds(self):
        head = self.batch("docs/guide.md", "changed\n")
        self.assertEqual(self.select(head, ref="refs/heads/main"), ("true", "true", "true", "true", [ARM]))
        self.assertEqual(self.select(head, ref="refs/tags/v1.2.3"), ("true", "true", "true", "true", [ARM, INTEL]))


if __name__ == "__main__":
    unittest.main()
