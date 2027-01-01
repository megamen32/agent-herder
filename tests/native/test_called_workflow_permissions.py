"""GitHub refuses to start a run when a called workflow asks for more than its caller grants."""
import re
from pathlib import Path

WORKFLOWS = Path(__file__).resolve().parents[2] / ".github/workflows"
LEVELS = {"none": 0, "read": 1, "write": 2}


def permissions(text: str, indent: str):
    """Pure: the permissions block at this indent; None when there is none."""
    block = re.search(rf"^{indent}permissions:\n((?:{indent}  [\w-]+: *\w+ *\n)+)", text, re.M)
    return None if not block else dict(re.findall(r"^ +([\w-]+): *(\w+)", block[1], re.M))


def jobs(text: str) -> list:
    return re.split(r"^  (?=[\w-]+:\n)", text.split("\njobs:\n", 1)[1], flags=re.M)[1:]


def called(job: str):
    found = re.search(r"^    uses: \./\.github/workflows/([\w.-]+)", job, re.M)
    return found[1] if found else None


def asked(files: dict, name: str) -> dict:
    """Pure: the most that a workflow and everything it calls asks for."""
    text = files[name]
    blocks = [permissions(text, "")] + [permissions(job, "    ") for job in jobs(text)] \
        + [asked(files, called(job)) for job in jobs(text) if called(job)]
    most: dict = {}
    for block in filter(None, blocks):
        for scope, level in block.items():
            most[scope] = max(level, most.get(scope, "none"), key=LEVELS.get)
    return most


def refused(files: dict) -> list:
    """Pure: calls that ask for a permission their caller does not grant."""
    found = []
    for name, text in sorted(files.items()):
        for job in jobs(text):
            grant = permissions(job, "    ")
            grant = permissions(text, "") if grant is None else grant
            if not called(job) or grant is None:
                continue
            found += [f"{name} -> {called(job)}: {scope}: {level}"
                      for scope, level in sorted(asked(files, called(job)).items())
                      if LEVELS[level] > LEVELS[grant.get(scope, "none")]]
    return found


def test_rule():
    callee = "on: x\npermissions:\n  contents: read\n\njobs:\n  a:\n    permissions:\n      statuses: read\n"
    caller = "on: x\npermissions:\n  contents: read\n\njobs:\n  b:\n    uses: ./.github/workflows/callee.yml\n"
    assert refused({"callee.yml": callee, "caller.yml": caller}) == ["caller.yml -> callee.yml: statuses: read"]
    wider = caller.replace("  b:\n", "  b:\n    permissions:\n      contents: read\n      statuses: read\n")
    assert refused({"callee.yml": callee, "caller.yml": wider}) == []


def test_every_caller_grants_what_the_called_workflow_asks_for():
    assert refused({path.name: path.read_text() for path in WORKFLOWS.glob("*.yml")}) == []
