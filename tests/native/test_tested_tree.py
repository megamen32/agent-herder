"""What passed in a PR on the same files does not run again on main; integration runs the full tier on the joined tree."""
import importlib.util
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("tested_tree", ROOT / "scripts/tested-tree.py")
tested_tree = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tested_tree)
FLOW = (ROOT / ".github/workflows/fleet-session.yml").read_text()
BROWSER = (ROOT / ".github/workflows/fleet-session-browser.yml").read_text()


def mark(name="tested-core-t", expired=False, head=1, repo=1):
    return {"name": name, "expired": expired, "workflow_run": {"repository_id": repo, "head_repository_id": head}}


def test_a_mark_counts_only_from_our_own_runs():
    for artifacts, wanted in [
        ([mark()], True), ([], False), ([mark(expired=True)], False), ([mark(head=2)], False),
        ([mark(name="tested-core-other")], False), ([{"name": "tested-core-t"}], False), ([mark(head=2), mark()], True),
    ]:
        assert tested_tree.passed(artifacts, "tested-core-t") is wanted, artifacts


def test_one_line_per_lane():
    marks = {"tested-native-t": [mark("tested-native-t")]}
    assert tested_tree.lines("t", lambda name: marks.get(name, [])) == ["core=false", "native=true", "browser=false"]


def job(text, name):
    return re.search(rf"^  {name}:\n(.*?)(?=^  [\w-]+:\n|\Z)", text, re.M | re.S)[1]


def test_every_lane_leaves_its_mark_and_asks_for_it():
    for lane, text, name in [("core", FLOW, "rust-core-tests"), ("native", FLOW, "native-recovery"),
                             ("browser", BROWSER, "native-recovery-browser")]:
        assert f"name: tested-{lane}-${{{{ env.TESTED_TREE }}}}" in job(text, name)
    for lane, name in [("core", "rust-core-tests"), ("native", "native-recovery"), ("browser", "browser-full")]:
        condition = re.search(r"^    if: (.+)$", job(FLOW, name), re.M)[1]
        # `!cancelled()`: without a gate (a PR, the night) or with a broken one the tests run.
        assert condition.endswith(" && !cancelled()") and f"needs.tested.outputs.{lane} != 'true'" in condition


def test_preflight_runs_fast_checks_but_not_full_lanes():
    fast = job(FLOW, "rust-fast")
    condition = re.search(r"^    if: (.+)$", fast, re.M)[1]
    assert "github.event_name == 'pull_request'" in condition
    assert "github.event_name == 'push' && github.ref == 'refs/heads/integration-preflight'" in condition
    for name in ("rust-core-tests", "native-recovery", "browser-full", "rust-core"):
        condition = re.search(r"^    if: (.+)$", job(FLOW, name), re.M)[1]
        assert "github.ref != 'refs/heads/integration-preflight'" in condition
        # The main-only `tested` job is skipped on integration. A status function overrides
        # Actions' implicit success() requirement on dependencies without ignoring cancellation.
        assert "!cancelled()" in condition
        if name != "rust-core":
            assert "needs.tested.outputs.integration != 'true'" in condition


def test_preflight_uses_main_when_a_push_has_no_pr_base():
    planner = job(FLOW, "rust-fast").split("- name: Affected crates\n", 1)[1].split("\n      - ", 1)[0]
    assert "BASE_REF: origin/${{ github.base_ref || 'main' }}" in planner
    assert 'scripts/affected-crates.py "$BASE_REF"' in planner
    # Explicit bash uses pipefail: a failed planner must not look like an empty plan.
    assert "shell: bash" in planner
