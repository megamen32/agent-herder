#!/usr/bin/env python3
"""Does a pull request need the heavy browser fixture job?

Pure core (`needed`) plus a thin edge (`main`). Usage:
  browser-fixture-needed.py <label,label,...> [permission-ui] < changed-files   -> prints true | false
The job itself always exists on a pull request, so it can be a required check: when the
change cannot touch the browser path the job ends green right after this decision.
"""
import sys

# Same set the workflow used as its `paths` filter before the filter moved here.
PATHS = ("crates/", "tests/native/", "integrations/chrome/", "deploy/fleet/owner-bootstrap/",
         "acceptance/native/")
FILES = (".github/workflows/fleet-session-browser.yml",)
# Stands of the static UI: only the light permission-ui lane runs them, no native owner is built for them.
STATIC_UI = "tests/native/web_ui_"
FORCE_LABEL = "full-ci"

# This static UI fixture needs only Node and Chromium, not the native recovery
# owner build. Keep the heavy predicate below unchanged.
PERMISSION_FILES = (
    "src/web-ui/design.css", "src/web-ui/tokens.css", "tests/native/web_ui_button_surfaces.mjs",
    "src/web-ui/native-permission.tsx", "src/web-ui/native-permission.css", "src/web-ui/main.tsx",
    "src/web-ui/session-metadata.tsx", "tests/native/web_ui_session_inspector.mjs",
    "tests/web-ui-progress.test.ts",
    "tests/native/web_ui_unfinished_empty.mjs", "tests/web-ui-unfinished.test.ts",
    "src/web-ui/composer-delivery.ts", "src/web-ui/composer-queue.tsx", "tests/native/web_ui_outbox_poll.mjs",
    "src/web-ui/rag-search-view.tsx", "tests/native/web_ui_rag_search.mjs",
    "src/web-ui/workflow-api.ts", "src/web-ui/workflow-screen.tsx", "tests/native/web_ui_workflow_run_receipt.mjs", "tests/native/web_ui_workflow_first_screen.mjs", "tests/workflow-web-ui.test.tsx",
    "src/web-ui/scheduled-tasks.tsx", "src/web-ui/quota-panel.tsx",
    "tests/native/web_ui_jobs_statistics.mjs", "tests/fixtures/activity-statistics.json",
    "src/web-ui/statistics-page.css", "src/web-ui/codex-navigation.tsx",
    "src/web-ui/session-sidebar.tsx", "tests/native/web_ui_session_pagination.mjs",
    "src/web-ui/quota-recovery-controls.tsx", "src/web-ui/fleet/RemoteSessionView.tsx",
    "tests/quota-recovery-controls.test.ts", "tests/native/web_ui_quota_wait.mjs",
    "tests/l69-ui-label-hint.test.ts", "crates/herder-http/src/panel/actions/session_rename.rs",
    "crates/herder-http/tests/fixtures/session_rename_cases.rs", "crates/herder/src/application/scoped_stop/session_rename.rs",
    "src/types/index.ts", "tests/native/web_ui_permission_reply.mjs", "tests/native-permission-ui.test.ts",
    "crates/herder-http/src/panel/actions.rs", "crates/herder/src/application/scoped_stop/permission_reply.rs",
    ".github/workflows/fleet-session-browser.yml", ".github/workflows/fleet-session.yml",
    "scripts/browser-fixture-needed.py", "tests/native/test_browser_fixture_needed.py",
    "package.json", "package-lock.json", "vite.config.ts",
)


def permission_needed(changed_files, labels) -> bool:
    if FORCE_LABEL in labels:
        return True
    return any(f in PERMISSION_FILES or (f.startswith("tsconfig") and f.endswith(".json") and "/" not in f)
               for f in changed_files)


def needed(changed_files, labels) -> bool:
    if FORCE_LABEL in labels:
        return True
    return any((f.startswith(PATHS) and not f.startswith(STATIC_UI)) or f in FILES for f in changed_files)


def main(argv) -> int:
    labels = [x for x in (argv[1].split(",") if len(argv) > 1 else []) if x]
    changed = [line.strip() for line in sys.stdin if line.strip()]
    check = permission_needed if len(argv) > 2 and argv[2] == "permission-ui" else needed
    print("true" if check(changed, labels) else "false")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
