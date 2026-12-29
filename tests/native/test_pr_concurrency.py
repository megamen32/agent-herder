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
