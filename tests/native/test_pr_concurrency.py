"""A pull request takes runners only for what somebody waits for: its newest commit, and no draft."""
import re
from pathlib import Path

import yaml

WORKFLOWS = Path(__file__).resolve().parents[2] / ".github/workflows"


def cancels_older_pr_runs(text: str) -> bool:
    """Pure: a top-level concurrency group that differs per PR and cancels what runs in it."""
    block = re.search(r"^concurrency:\n((?:[ \t]+.*\n|\n)+)", text, re.M)
    if not block:
        return False
    group = re.search(r"^  group: (.+)$", block[1], re.M)
    cancel = re.search(r"^  cancel-in-progress: (.+)$", block[1], re.M)
    return bool(
        group and re.search(r"github\.ref\b|pull_request\.number", group[1])
        and cancel and (cancel[1] == "true" or "== 'pull_request'" in cancel[1])
    )


def test_rule():
    good = "concurrency:\n  group: a-${{ github.ref }}\n  cancel-in-progress: true\n"
    assert cancels_older_pr_runs(good)
    assert not cancels_older_pr_runs("jobs:\n")
    assert not cancels_older_pr_runs(good.replace("true", "false"))
    assert not cancels_older_pr_runs(good.replace("-${{ github.ref }}", ""))


def test_every_pr_workflow_cancels_its_older_runs():
    texts = {path.name: path.read_text() for path in WORKFLOWS.glob("*.yml")}
    on_pr = [name for name, text in texts.items() if re.search(r"^  pull_request:", text, re.M)]
    assert on_pr
    assert [name for name in on_pr if not cancels_older_pr_runs(texts[name])] == []


def runs_for_drafts(text: str) -> list[str]:
    """Pure: the jobs that a draft would start, and the events missing to end its checks and to begin them again."""
    flow = yaml.safe_load(text)
    types = (flow[True]["pull_request"] or {}).get("types", [])
    missing = [kind for kind in ("ready_for_review", "converted_to_draft") if kind not in types]
    def starts(job: dict) -> bool:
        rule = str(job.get("if", ""))
        after_skipped = "needs" in job and "cancelled()" not in rule and "always()" not in rule
        never_on_pr = re.search(r"event_name (== 'push'|!= 'pull_request' &&)", rule)
        return not (after_skipped or never_on_pr or "!github.event.pull_request.draft" in rule)
    return missing + [name for name, job in flow["jobs"].items() if starts(job)]


def test_draft_rule():
    flow = "on:\n  pull_request:\n    types: [%s]\njobs:\n  a:\n    if: %s\n  b:\n    needs: a\n"
    kinds = "opened, ready_for_review, converted_to_draft"
    assert runs_for_drafts(flow % (kinds, "x && !github.event.pull_request.draft")) == []
    assert runs_for_drafts(flow % (kinds, "x")) == ["a"]
    assert runs_for_drafts(flow % (kinds, "github.event_name == 'push'")) == []
    assert runs_for_drafts(flow % ("opened", "x && !github.event.pull_request.draft")) == ["ready_for_review", "converted_to_draft"]


def test_a_draft_takes_no_runner():
    texts = {path.name: path.read_text() for path in WORKFLOWS.glob("*.yml")}
    on_pr = {name: text for name, text in texts.items() if re.search(r"^  pull_request:", text, re.M)}
    assert {name: found for name, text in on_pr.items() if (found := runs_for_drafts(text))} == {}
