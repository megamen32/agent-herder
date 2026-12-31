import importlib.util
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("browser_fixture_needed", ROOT / "scripts/browser-fixture-needed.py")
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)


class Needed(unittest.TestCase):
    def test_runs_when_a_path_that_can_change_the_browser_path_changes(self):
        for f in ("crates/herder/src/adapters/chatgpt/composer.js", "tests/native/browser_adapter_smoke.py",
                  "integrations/chrome/manifest.json", "deploy/fleet/owner-bootstrap/Cargo.toml",
                  "acceptance/native/run.sh", ".github/workflows/fleet-session-browser.yml"):
            self.assertTrue(m.needed([f], []), f)

    def test_docs_only_and_unrelated_changes_do_not_need_the_heavy_fixture(self):
        self.assertFalse(m.needed(["docs/dev-release.md", "ROADMAP.md", "deploy/fleet/owner_list.py", "src/web-ui/a.tsx"], []))
        self.assertFalse(m.needed([], []))

    def test_static_ui_stands_do_not_build_the_native_owner(self):
        # Seen 29.12: #1708, #1711 and #1712 spent 94 machine minutes on it without touching a crate.
        ui = ["src/web-ui/a.tsx", "tests/native/web_ui_jobs_statistics.mjs"]
        self.assertFalse(m.needed(ui, []))
        self.assertTrue(m.permission_needed(ui, []), "their own light lane still runs")
        self.assertTrue(m.needed(ui + ["tests/native/browser_adapter_fixture.mjs"], []))

    def test_the_heavy_lanes_use_no_static_ui_stand(self):
        self.assertNotIn(m.STATIC_UI, (ROOT / "tests/native/browser_fixture_lanes.sh").read_text())

    def test_the_full_ci_label_forces_the_fixture(self):
        self.assertTrue(m.needed(["docs/x.md"], ["full-ci"]))

    def test_one_relevant_file_among_many_is_enough(self):
        self.assertTrue(m.needed(["docs/x.md", "crates/herder-http/src/main.rs"], []))

    def test_similar_prefixes_do_not_match(self):
        self.assertFalse(m.needed(["crates-notes.md", "tests/nativefoo/x.py", "integrations/chrome-extra/a"], []))

    def test_permission_browser_relevance_is_independent_of_heavy_fixture(self):
        for f in ("src/web-ui/native-permission.tsx", "src/web-ui/native-permission.css",
                  "src/web-ui/main.tsx", "tests/native/web_ui_permission_reply.mjs",
                  "tests/native-permission-ui.test.ts", "crates/herder-http/src/panel/actions.rs",
                  "crates/herder/src/application/scoped_stop/permission_reply.rs",
                  ".github/workflows/fleet-session-browser.yml", ".github/workflows/fleet-session.yml",
                  "scripts/browser-fixture-needed.py", "tests/native/test_browser_fixture_needed.py",
                  "package-lock.json", "vite.config.ts", "tsconfig.json"):
            self.assertTrue(m.permission_needed([f], []), f)
        self.assertFalse(m.needed(["src/web-ui/native-permission.tsx"], []),
                         "permission-only UI changes must not start heavy native build")
        self.assertTrue(m.permission_needed(["docs/x.md"], ["full-ci"]))

    def test_inspector_rename_fixture_uses_same_static_browser_lane(self):
        for f in ("src/web-ui/session-metadata.tsx", "tests/native/web_ui_session_inspector.mjs",
                  "tests/l69-ui-label-hint.test.ts", "crates/herder-http/src/panel/actions/session_rename.rs",
                  "crates/herder-http/tests/fixtures/session_rename_cases.rs",
                  "crates/herder/src/application/scoped_stop/session_rename.rs"):
            self.assertTrue(m.permission_needed([f], []), f)
        self.assertFalse(m.needed(["src/web-ui/session-metadata.tsx"], []))
        workflow=(ROOT / ".github/workflows/fleet-session-browser.yml").read_text()
        self.assertIn("node tests/native/web_ui_session_inspector.mjs | tee", workflow)
        self.assertEqual(workflow.count("npm run build:core"),1)

    def test_unfinished_coverage_fixture_uses_same_static_browser_lane(self):
        for f in ("src/web-ui/session-metadata.tsx", "tests/native/web_ui_unfinished_empty.mjs", "tests/web-ui-unfinished.test.ts"):
            self.assertTrue(m.permission_needed([f], []), f)
        self.assertFalse(m.needed(["src/web-ui/session-metadata.tsx"], []))
        workflow=(ROOT / ".github/workflows/fleet-session-browser.yml").read_text()
        self.assertEqual(workflow.count("node tests/native/web_ui_unfinished_empty.mjs | tee"),1)
        self.assertEqual(workflow.count("npm run build:core"),1)

    def test_split_rag_and_jobs_fixtures_use_same_static_browser_lane(self):
        for f in ("tests/native/web_ui_rag_search.mjs", "tests/native/web_ui_jobs_statistics.mjs",
                  "src/web-ui/rag-search-view.tsx", "src/web-ui/scheduled-tasks.tsx", "src/web-ui/quota-panel.tsx"):
            self.assertTrue(m.permission_needed([f], []), f)
        for f in ("src/web-ui/rag-search-view.tsx", "src/web-ui/scheduled-tasks.tsx", "src/web-ui/quota-panel.tsx",
                  "src/web-ui/statistics-page.css", "src/web-ui/codex-navigation.tsx"):
            self.assertTrue(m.permission_needed([f], []), f)
            self.assertFalse(m.needed([f], []), f)
        workflow=(ROOT / ".github/workflows/fleet-session-browser.yml").read_text()
        for fixture in ("web_ui_rag_search.mjs", "web_ui_jobs_statistics.mjs"):
            self.assertEqual(workflow.count(f"node tests/native/{fixture} | tee"),1)
        self.assertEqual(workflow.count("npm run build:core"),1)

    def test_outbox_poll_fixture_uses_same_static_browser_lane(self):
        for f in ("tests/native/web_ui_outbox_poll.mjs", "src/web-ui/composer-delivery.ts", "src/web-ui/main.tsx", "src/web-ui/composer-queue.tsx"):
            self.assertTrue(m.permission_needed([f], []), f)
        self.assertFalse(m.needed(["src/web-ui/composer-delivery.ts"], []))
        workflow=(ROOT / ".github/workflows/fleet-session-browser.yml").read_text()
        self.assertEqual(workflow.count("node tests/native/web_ui_outbox_poll.mjs | tee"),1)
        self.assertEqual(workflow.count("npm run build:core"),1)

    def test_session_pagination_uses_same_static_browser_lane(self):
        for f in ("tests/native/web_ui_session_pagination.mjs", "src/web-ui/session-sidebar.tsx", "src/web-ui/main.tsx"):
            self.assertTrue(m.permission_needed([f], []), f)
        self.assertFalse(m.needed(["src/web-ui/session-sidebar.tsx"], []))
        workflow=(ROOT / ".github/workflows/fleet-session-browser.yml").read_text()
        self.assertEqual(workflow.count("node tests/native/web_ui_session_pagination.mjs | tee"),1)
        self.assertEqual(workflow.count("npm run build:core"),1)

    def test_workflow_receipt_fixture_uses_same_static_browser_lane(self):
        for f in ("src/web-ui/workflow-api.ts", "src/web-ui/workflow-screen.tsx", "tests/native/web_ui_workflow_first_screen.mjs", "tests/native/web_ui_workflow_run_receipt.mjs", "tests/workflow-web-ui.test.tsx"):
            self.assertTrue(m.permission_needed([f], []), f)
        self.assertFalse(m.needed(["src/web-ui/workflow-screen.tsx"], []))
        workflow=(ROOT / ".github/workflows/fleet-session-browser.yml").read_text()
        self.assertEqual(workflow.count("node tests/native/web_ui_workflow_first_screen.mjs | tee"),1)
        self.assertEqual(workflow.count("node tests/native/web_ui_workflow_run_receipt.mjs | tee"),1)
        self.assertEqual(workflow.count("npm run build:core"),1)

    def test_permission_browser_does_not_trigger_unrelated_heavy_changes(self):
        for f in ("docs/overview.md", "src/web-ui/unrelated.tsx",
                  "tests/native/other_fixture.py", "crates/herder/src/other.rs",
                  "src/web-ui/native-permission-example.tsx"):
            self.assertFalse(m.permission_needed([f], []), f)
        self.assertFalse(m.permission_needed([], []))
        self.assertTrue(m.needed(["tests/native/other_fixture.py"], []))


if __name__ == "__main__":
    unittest.main()
