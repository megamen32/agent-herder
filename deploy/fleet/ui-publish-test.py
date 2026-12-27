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

    def test_plan_skips_the_current_release_and_one_without_files(self):
        self.assertEqual(u.plan(current_sha=NEW, target_sha=NEW, available=True)["action"], "skip")
        self.assertIn("warning", u.plan(current_sha=OLD, target_sha=NEW, available=False))
        self.assertEqual(u.plan(current_sha=OLD, target_sha=NEW, available=True)["action"], "publish")
        self.assertEqual(u.plan(current_sha=None, target_sha=NEW, available=True)["action"], "publish")


class Edges(unittest.TestCase):
    def args(self, **changed):
        return Namespace(**{"rollback": False, "same_revision_config": False, "sha": NEW, "ui_dist": Path("/ci"), **changed})

    def effects(self, log, served_html=HTML_NEW, index_html=HTML_NEW, stage_ok=True):
        return u.Effects(
            current_sha=lambda: OLD,
            index_html=lambda: index_html,
            stage=lambda: log.append("stage") if stage_ok else (_ for _ in ()).throw(OSError("disk full")),
            switch=lambda sha, expect: log.append(f"switch {sha[:1]}<-{expect[:1]}"),
            served_html=lambda: served_html,
        )

    def run_publish(self, **changed):
        log = []
        return u.publish(NEW, self.effects(log, **changed)), log

    def test_matching_bundle_publishes_and_keeps_the_new_release(self):
        result, log = self.run_publish()
        self.assertEqual(result["state"], "published")
        self.assertEqual(log, ["stage", "switch a<-b"])

    def test_served_bundle_mismatch_switches_back_and_warns_loudly_but_does_not_raise(self):
        result, log = self.run_publish(served_html=HTML_OLD)
        self.assertEqual(result["state"], "reverted")
        self.assertIn("index-NEW11111.js", result["warning"])
        self.assertEqual(log, ["stage", "switch a<-b", "switch b<-a"])

    def test_files_that_cannot_be_installed_warn_and_leave_the_current_ui(self):
        result, log = self.run_publish(stage_ok=False)
        self.assertEqual((result["state"], log), ("warning", []))

    def test_no_files_leave_the_current_ui_with_a_warning(self):
        result, log = self.run_publish(index_html=None)
        self.assertEqual((result["state"], log), ("skipped", []))
        self.assertIn("--ui-dist", result["warning"])

    def test_a_promote_takes_the_ci_files_and_a_rollback_the_release_on_disk(self):
        seen = []
        effects = lambda dist, sha: seen.append(dist) or self.effects([])
        done = {"state": "completed"}
        self.assertEqual(u.attach(done, self.args(), effects=effects)["ui"]["state"], "published")
        self.assertEqual(u.attach(done, self.args(rollback=True), effects=effects)["ui"]["state"], "published")
        self.assertEqual(seen, [Path("/ci"), None])

    def test_attach_ignores_config_only_and_unfinished_runs(self):
        self.assertEqual(u.attach({"state": "completed"}, self.args(same_revision_config=True)), {"state": "completed"})
        self.assertEqual(u.attach({"state": "failed"}, self.args()), {"state": "failed"})


if __name__ == "__main__":
    unittest.main()
