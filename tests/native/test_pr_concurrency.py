"""A newer commit of a pull request ends the checks of the older one, so they do not hold runners."""
import re
from pathlib import Path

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


def jobs_of_a_draft(text: str) -> list[str]:
    """Pure: the first jobs of a PR workflow (those that need no other) that start although the PR is a draft."""
    jobs = re.split(r"^  (?=[\w-]+:\n)", text.split("\njobs:\n", 1)[1], flags=re.M)[1:]
    conditions = {job.split(":", 1)[0]: re.search(r"^    if: (.+)$", job, re.M) for job in jobs if "\n    needs:" not in job}
    never = ("pull_request.draft", "event_name == 'push'", "github.event_name != 'pull_request' &&", "(github.event_name != 'pull_request' || contains(")
    return [name for name, found in conditions.items() if not found or not (found[1].startswith('inputs.integration') or any(part in found[1] for part in never))]


def test_a_draft_only_classifies_and_runs_the_fast_rust_lane():
    # 30.12: a PR that had never been compiled waited in a queue of over an hour and took places from the others.
    assert jobs_of_a_draft("on:\njobs:\n  a:\n    runs-on: x\n  b:\n    needs: a\n") == ["a"]
    texts = {path.name: path.read_text() for path in WORKFLOWS.glob("*.yml")}
    on_pr = {name: text for name, text in texts.items() if re.search(r"^  pull_request:\n    types:", text, re.M)}
    assert len(on_pr) == 5
    assert {name: jobs_of_a_draft(text) for name, text in on_pr.items() if jobs_of_a_draft(text)} == {"fleet-session.yml": ["scope"]}
    # The fast lane depends on classification and uses one runner for a draft.
    assert "needs: scope" in on_pr["fleet-session.yml"].split("  rust-fast:\n", 1)[1].split("    runs-on:", 1)[0]
    assert """&& '["draft"]' ||""" in on_pr["fleet-session.yml"]
    assert [name for name, text in on_pr.items() if "ready_for_review" not in text] == []

def test_integration_mode_allocates_no_runner_for_an_own_pr():
    for path in WORKFLOWS.glob("*.yml"):
        text = path.read_text()
        if not re.search(r"^  pull_request:", text, re.M):
            continue
        jobs = re.split(r"^  (?=[\w-]+:\n)", text.split("\njobs:\n", 1)[1], flags=re.M)[1:]
        for job in jobs:
            if "\n    needs:" in job:
                continue
            condition = re.search(r"^    if: (.+)$", job, re.M)[1]
            assert ("github.event.pull_request.head.repo.full_name != github.repository" in condition
                    and "vars.INTEGRATION_CI == 'off'" in condition
                    or condition.startswith(("inputs.integration", "github.event_name == 'push' &&"))), (path.name, condition)
