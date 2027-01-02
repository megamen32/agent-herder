"""Stable-by-itself: pure rules, the public package scan, and the tick edge with fakes."""
import argparse
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import release_channel as rc  # noqa: E402
import stable_release as m  # noqa: E402

HOUR = 60 * 60 * 1000


class Rules(unittest.TestCase):
    def test_next_version_finalizes_a_trial_and_bumps_patches(self):
        self.assertEqual(m.next_version(["dev"]), "v0.1.0")
        self.assertEqual(m.next_version(["dev", "v0.3.0-rc.1"]), "v0.3.0")
        self.assertEqual(m.next_version(["v0.3.0-rc.1", "v0.3.0"]), "v0.3.1")
        self.assertEqual(m.next_version(["v0.3.0", "v0.10.2-rc.3"]), "v0.3.1")
        self.assertEqual(m.next_version(["v0.3.0"], base="v0.3.0"), "v0.3.1")
        with self.assertRaises(ValueError):
            m.next_version([], base="v0.3.0-rc.1")

    def test_repairs_only_gate(self):
        self.assertIsNone(m.repair_error(["fix: crash", "fix(core): another", "revert: bad"], True))
        self.assertIn("not repairs only", m.repair_error(["fix: crash", "feat: new panel"], True))
        self.assertIn("not built on", m.repair_error(["fix: crash"], False))
        self.assertIn("no repair commits", m.repair_error([], True))

    def test_scan_finds_secrets_private_addresses_and_personal_data(self):
        text = (b"ghp_" + b"A" * 24 + b" 192.168.1.20 /home/alice/x /var/lib/bezbrowser/alice/state "
                b"user@gmail.com +7 999 123-45-67")
        hits = m.changes(text, text_only=True)
        self.assertGreaterEqual(hits["secret"], 1)
        self.assertEqual(hits["private address"], 1)
        self.assertGreaterEqual(hits["personal path"], 2)
        self.assertEqual(hits["personal email"], 1)
        self.assertEqual(hits["personal phone"], 1)
        self.assertEqual(m.changes(b"127.0.0.1 /home/runner/work /home/user/x info@openssl.org"), {})

    def test_scan_public_package_checks_source_and_content(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            bin_dir, web, out = tmp / "bin", tmp / "web", tmp / "out"
            bin_dir.mkdir(); web.mkdir(); out.mkdir()
            (bin_dir / "herder-http").write_text("#!/bin/sh\necho ok\n")
            (web / "index.html").write_text("clean")
            sha = "a" * 40
            rc.pack(bin_dir, web, "v0.3.0", sha, out)
            bundle = out / rc.bundle_name()
            self.assertEqual(m.scan_public_package(bundle, sha), [])
            self.assertTrue(any("SOURCE_SHA" in e for e in m.scan_public_package(bundle, "b" * 40)))
            (web / "index.html").write_text("ghp_" + "B" * 24 + " 10.0.0.8 /home/alice/key")
            rc.pack(bin_dir, web, "v0.3.0", sha, out)
            errors = m.scan_public_package(bundle, sha)
            self.assertTrue(any("secret" in e for e in errors), errors)
            self.assertTrue(any("private address" in e for e in errors), errors)
            self.assertTrue(any("personal path" in e for e in errors), errors)

    def test_candidate_decision_covers_stability_evidence(self):
        ready = {
            "sha": "a" * 40, "elapsed_ms": 2 * HOUR + 1, "restarts": 0, "faults": [],
            "rejected": None, "already_stable": False, "full_ci": True, "health_ok": True,
            "health_failed": 0, "chat": {"assistant_messages": 2, "completed_tasks": 1, "confirmed_intents": 1, "faults": 0},
            "delivery": {"delivered": 3, "faults": 0}, "hand_out": {"runs": 1, "worked": 1, "failed": 0},
            "scan_errors": [],
        }
        cases = [
            (ready, "release"),
            ({**ready, "elapsed_ms": HOUR}, "wait"),
            ({**ready, "full_ci": False}, "wait"),
            ({**ready, "restarts": 1}, "reject"),
            ({**ready, "faults": ["rolled_back"]}, "reject"),
            ({**ready, "rejected": "health check failed"}, "reject"),
            ({**ready, "health_ok": False}, "reject"),
            ({**ready, "health_failed": 1}, "reject"),
            ({**ready, "chat": {"assistant_messages": 0, "completed_tasks": 1, "confirmed_intents": 1, "faults": 0}}, "wait"),
            ({**ready, "chat": {"assistant_messages": 1, "completed_tasks": 1, "confirmed_intents": 1, "faults": 2}}, "reject"),
            ({**ready, "delivery": {"delivered": 0, "faults": 0}}, "wait"),
            ({**ready, "delivery": {"delivered": 1, "faults": 1}}, "reject"),
            ({**ready, "hand_out": {"runs": 1, "worked": 0, "failed": 0}}, "wait"),
            ({**ready, "hand_out": {"runs": 1, "worked": 1, "failed": 1}}, "reject"),
            ({**ready, "scan_errors": ["bin/x: secret x1"]}, "blocked"),
            ({**ready, "already_stable": True}, "already"),
        ]
        for facts, expected in cases:
            with self.subTest(expected=expected, facts=facts):
                self.assertEqual(m.candidate_decision(facts)[0], expected)

    def test_hand_out_tail_counts_only_real_work_and_errors(self):
        with tempfile.TemporaryDirectory() as tmp:
            history = Path(tmp) / "history.jsonl"
            start = 1_000_000
            rows = [
                {"request_key": "hand-out:x", "updated_at_ms": start + 1, "state": "completed", "result": []},
                {"request_key": "hand-out:y", "updated_at_ms": start + 2, "state": "completed", "result": [{"id": "a"}]},
                {"request_key": "hand-out:z", "updated_at_ms": start + 3, "state": "failed", "result": None},
                {"request_key": "other", "updated_at_ms": start + 4, "state": "completed", "result": [1]},
                {"request_key": "hand-out:old", "updated_at_ms": start - 1, "state": "completed", "result": [1]},
            ]
            history.write_text("".join(json.dumps(r) + "\n" for r in rows))
            journal = {"candidate": {"hand_out": {"runs": 0, "worked": 0, "failed": 0}}}
            m.update_hand_out(history, journal, start)
            self.assertEqual(journal["candidate"]["hand_out"], {"runs": 3, "worked": 1, "failed": 1})


class Tick(unittest.TestCase):
    def args(self, tmp):
        return argparse.Namespace(
            journal=tmp / "journal.json", catalog=tmp / "catalog", db=tmp / "state.db",
            history=tmp / "history.jsonl", topics=tmp / "topics", env_file=tmp / "env",
            notify_bin="/nonexistent", unit="agent-herder.service", port=18787,
            repo="owner/repo", now=10 * HOUR,
        )

    def setUp(self):
        self.tmp_obj = tempfile.TemporaryDirectory()
        self.tmp = Path(self.tmp_obj.name)
        self.args_ = self.args(self.tmp)
        self.sha = "a" * 40
        self.start = self.args_.now - 2 * HOUR - 60000
        self.running = {"sha": self.sha, "pid": 42, "start_ms": self.start, "binary": "/x",
                        "binary_sha256": "abc", "faults": []}
        self.releases = [{"tag_name": "v0.3.0-rc.1", "draft": False, "target_commitish": "x"}]
        self.scan = []
        self.notify_ok = True
        self.created = []
        patches = [
            mock.patch.object(m, "running_build", lambda c, u: (self.running, None)),
            mock.patch.object(m, "probe_health", lambda p: (True, f"0.3.0-dev.42+g{self.running['sha'][:12]}")),
            mock.patch.object(m, "verify_binary", lambda c: True),
            mock.patch.object(m, "update_hand_out", self.fake_update),
            mock.patch.object(m, "published_releases", lambda a, j, n, force=False: self.releases),
            mock.patch.object(m, "full_check", lambda a, j, s, n, force=False: {"ok": True, "run_id": 7}),
            mock.patch.object(m, "chat_activity", lambda db, s, n: {
                "assistant_messages": 3, "completed_tasks": 2, "confirmed_intents": 2, "faults": 0}),
            mock.patch.object(m, "delivery_activity", lambda db, t, s, n: {"delivered": 2, "faults": 0}),
            mock.patch.object(m, "scan_first_stable", lambda a, j, sha, run, n: list(self.scan)),
            mock.patch.object(m, "tag_sha", lambda a, tag: None),
            mock.patch.object(m, "create_tag", self.fake_create),
            mock.patch.object(m, "notify_owner", self.fake_notify),
        ]
        self.patches = patches
        for p in patches:
            p.start()
        self.notify_calls = []

    def tearDown(self):
        for p in reversed(self.patches):
            p.stop()
        self.tmp_obj.cleanup()

    def fake_update(self, history, journal, start):
        journal["candidate"]["hand_out"] = {"runs": 1, "worked": 1, "failed": 0}

    def fake_create(self, args, tag, sha):
        self.created.append((tag, sha))
        return True

    def fake_notify(self, args, tag, sha, when_ms):
        self.notify_calls.append((tag, sha))
        return self.notify_ok

    def test_release_is_tagged_once_and_owner_is_told_once(self):
        first = m.tick(self.args_, self.args_.journal)
        self.assertEqual((first["action"], first["tag"]), ("release", "v0.3.0"))
        self.assertEqual(self.created, [("v0.3.0", self.sha)])
        self.releases = self.releases + [{"tag_name": "v0.3.0", "draft": False, "target_commitish": self.sha}]
        second = m.tick(self.args_, self.args_.journal)
        self.assertIn(second["action"], ("already", "release"))
        self.assertEqual(len(self.created), 1)
        self.assertEqual(self.notify_calls, [("v0.3.0", self.sha)])
        m.tick(self.args_, self.args_.journal)
        self.assertEqual(self.notify_calls, [("v0.3.0", self.sha)])
        self.assertEqual(m.load_journal(self.args_.journal)["notified"]["v0.3.0"], self.args_.now)

    def test_the_same_number_cannot_be_promoted_on_a_second_commit(self):
        self.releases += [{"tag_name": "v0.3.0", "target_commitish": "another-commit"}]
        out = m.tick(self.args_, self.args_.journal)
        self.assertIn("bump the product version", out["reason"])
        self.assertEqual(out["rollout"], "enable")
        self.assertEqual(self.created, [])

    def test_a_crashed_candidate_is_rejected_not_published(self):
        self.running["faults"] = ["systemd restarts > 0"]
        out = m.tick(self.args_, self.args_.journal)
        self.assertEqual(out["action"], "rejected")
        self.assertEqual(self.created, [])
        self.assertEqual(out["rollout"], "enable")

    def test_a_package_with_a_secret_never_holds_rollout(self):
        self.running["start_ms"] = self.args_.now - 30 * 60 * 1000
        self.scan = ["agent-herder/web-static/index.html: secret x1"]
        self.args_.apply_rollout = True
        with mock.patch.object(m, "set_rollout", return_value=True) as switch:
            out = m.tick(self.args_, self.args_.journal)
        self.assertEqual((out["action"], out["rollout"]), ("blocked", "enable"))
        switch.assert_called_once_with(self.args_, True)
        self.assertEqual(self.created, [])
        journal = m.load_journal(self.args_.journal)
        self.assertIsNone(journal["soak"])
        self.assertIn("package check", journal["rejected"][self.sha])

    def test_daily_soak_waits_for_full_ci_and_holds_a_clean_candidate(self):
        self.running["start_ms"] = self.args_.now - 30 * 60 * 1000
        with mock.patch.object(m, "full_check", return_value={"ok": False}):
            out = m.tick(self.args_, self.args_.journal)
        self.assertEqual((out["action"], out["rollout"]), ("wait", "enable"))
        self.assertIsNone(m.load_journal(self.args_.journal)["soak"])
        out = m.tick(self.args_, self.args_.journal)
        self.assertEqual(out["action"], "wait")
        self.assertEqual(out["rollout"], "disable")
        journal = m.load_journal(self.args_.journal)
        self.assertEqual(journal["soak"]["sha"], self.sha)
        self.assertFalse(journal["soak"]["completed"])
        # A new candidate continues the same day's soak.
        other = {**self.running, "sha": "b" * 40, "pid": 43, "start_ms": self.args_.now - 5 * 60 * 1000}
        self.running = other
        out = m.tick(self.args_, self.args_.journal)
        self.assertEqual(out["rollout"], "disable")
        self.assertEqual(m.load_journal(self.args_.journal)["soak"]["sha"], "b" * 40)
        self.running["faults"] = ["rolled back"]
        out = m.tick(self.args_, self.args_.journal)
        self.assertEqual(out["rollout"], "enable")


if __name__ == "__main__":
    unittest.main()
