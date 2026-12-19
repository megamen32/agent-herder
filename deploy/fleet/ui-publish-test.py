import importlib.util
from argparse import Namespace
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("ui_publish", ROOT / "deploy/fleet/ui_publish.py")
u = importlib.util.module_from_spec(spec)
spec.loader.exec_module(u)
NEW, OLD = "a" * 40, "b" * 40
HTML_NEW = '<script type="module" src="/assets/index-NEW11111.js"></script><link href="/assets/index-CSS22222.css">'
HTML_OLD = '<script type="module" src="/assets/index-OLD11111.js"></script><link href="/assets/index-CSS22222.css">'


class Pure(unittest.TestCase):
    def test_asset_names_reads_script_and_style_references_only_from_assets(self):
        html = HTML_NEW + '<img src="/other/x.png"><a href="https://x/assets/skip.js">'
        self.assertEqual(u.asset_names(HTML_NEW), frozenset({"index-NEW11111.js", "index-CSS22222.css"}))
        self.assertEqual(u.asset_names(html), frozenset({"index-NEW11111.js", "index-CSS22222.css"}))

    def test_serving_matches_when_the_served_page_references_the_built_bundle(self):
        self.assertEqual(u.verify_serving(HTML_NEW, HTML_NEW), ("ok", []))

    def test_serving_mismatch_names_the_bundle_that_is_not_served(self):
        self.assertEqual(u.verify_serving(HTML_NEW, HTML_OLD), ("mismatch", ["index-NEW11111.js"]))

    def test_plan_skips_the_current_release_and_a_source_at_another_sha(self):
        self.assertEqual(u.plan(current_sha=NEW, target_sha=NEW, source_sha=NEW)["action"], "skip")
        self.assertEqual(u.plan(current_sha=OLD, target_sha=NEW, source_sha=OLD)["action"], "skip")
        self.assertIn("warning", u.plan(current_sha=OLD, target_sha=NEW, source_sha=OLD))
        self.assertEqual(u.plan(current_sha=OLD, target_sha=NEW, source_sha=NEW)["action"], "publish")
        self.assertEqual(u.plan(current_sha=None, target_sha=NEW, source_sha=NEW)["action"], "publish")


class Edges(unittest.TestCase):
    def args(self):
        return Namespace(rollback=False, same_revision_config=False, sha=NEW)

    def run_publish(self, served_html, *, build_ok=True, switch_ok=True):
        log = []
        fx = u.Effects(
            current_sha=lambda: OLD,
            source_sha=lambda: NEW,
            build=lambda: log.append("build") or (HTML_NEW if build_ok else (_ for _ in ()).throw(OSError("vite failed"))),
            stage=lambda html: log.append("stage"),
            switch=lambda sha, expect: log.append(f"switch {sha[:1]}<-{expect[:1]}") or switch_ok or (_ for _ in ()).throw(OSError("switch")),
            served_html=lambda: served_html,
        )
        return u.publish(NEW, fx), log

    def test_matching_bundle_publishes_and_keeps_the_new_release(self):
        result, log = self.run_publish(HTML_NEW)
        self.assertEqual(result["state"], "published")
        self.assertEqual(log, ["build", "stage", "switch a<-b"])

    def test_served_bundle_mismatch_switches_back_and_warns_loudly_but_does_not_raise(self):
        result, log = self.run_publish(HTML_OLD)
        self.assertEqual(result["state"], "reverted")
        self.assertIn("index-NEW11111.js", result["warning"])
        self.assertEqual(log, ["build", "stage", "switch a<-b", "switch b<-a"])

    def test_a_failed_build_warns_and_leaves_the_current_ui(self):
        result, log = self.run_publish(HTML_NEW, build_ok=False)
        self.assertEqual(result["state"], "warning")
        self.assertEqual(log, ["build"])

    def test_skip_when_already_current(self):
        fx = u.Effects(current_sha=lambda: NEW, source_sha=lambda: NEW, build=None, stage=None, switch=None, served_html=None)
        self.assertEqual(u.publish(NEW, fx)["state"], "skipped")

    def test_attach_ignores_rollbacks_and_non_completed_results(self):
        rollback = Namespace(rollback=True, same_revision_config=False, sha=NEW)
        self.assertEqual(u.attach({"state": "completed"}, rollback, None), {"state": "completed"})
        self.assertEqual(u.attach({"state": "failed"}, self.args(), None), {"state": "failed"})


if __name__ == "__main__":
    unittest.main()
