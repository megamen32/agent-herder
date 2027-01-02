import datetime as dt
import json
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import ci_marks as ci
import ci_marks_future as future

TODAY = dt.date(2027, 1, 2)
MARK = "# CI-MARK change example size=S {} -- future work\n"


def report(tree, results=None):
    marks, _ = ci.collect_marks(tree)
    return {row["id"]: row for row in ci.scan_report("example", "head", tree, marks, TODAY, results)["marks"]}


def test_scanner_conditions_and_deferred_inputs():
    tree = {f"{i}.py": (MARK.replace("example", f"m-{i}").format(f"when={condition}") + scope)
            for i, (condition, scope) in enumerate([
                ("gone:old/lib", ""), ("unused:Temporary", "Temporary\n"),
                ("mark:missing", ""), ("mark:m-0", ""), ("item:dependent", ""),
                ("probe:ready", ""), ("date:2027-01-02", ""),
            ])}
    tree["ci-marks.toml"] = '''
[[mark]]
kind = "change"
id = "empty"
size = "S"
count = "old_use"
in = ["app/**"]
when = "count0"
'''
    assert {id for id, row in report(tree).items() if row["when_true"]} == {"m-0", "m-1", "m-2", "m-6", "empty"}
    tree.update({"old/lib/link": None, "outside": "Temporaryish\nTemporary()\n", "app/main": "old_use"})
    assert {id for id, row in report(tree).items() if row["when_true"]} == {"m-2", "m-6"}
    assert report({"bad.py": MARK.format("when=count0")})["example"]["state"] == "malformed"


def test_when_lint_checks_exact_name_and_opt_out_and_removal():
    mark = MARK.format("when=test:project::test_ready")
    good = '#[test]\n#[ignore = "CI-MARK example"]\nfn test_ready() {}\n'
    path = "src/project.rs"
    base = {"mark.py": mark, path: good}
    assert ci.pr_findings({}, base) == ([], [])
    assert "wrong_skip" in ci.pr_findings(base, {**base, path: good.replace("example", "other")})[0][0]
    assert "missing" in ci.pr_findings({}, {**base, "mark.py": mark.replace("project::", "absent::")})[0][0]
    assert "R3" in ci.pr_findings(base, {path: good})[0][0]
    assert ci.pr_findings(base, {path: good.replace('#[ignore = "CI-MARK example"]\n', "")}) == ([], [])


def test_self_mark_done_can_be_removed_without_deleting_the_test():
    path = "src/project.rs"
    active = "#[test]\nfn test_ready() {}\n"
    base = {path: MARK.format("done=test:project::test_ready") + active.replace(
        "fn", '#[ignore = "CI-MARK example"]\nfn')}
    assert ci.pr_findings({}, base) == ([], [])
    assert ci.pr_findings(base, {path: active}) == ([], [])
    assert "R3" in ci.pr_findings(base, {})[0][0]
    assert ci.pr_findings(base, {}, "CI-Mark-Exempt: example test superseded") == ([], ["example"])


def test_grow_ratchet_and_target():
    cfg = r'''
[[mark]]
kind = "change"
id = "adapters"
size = "S"
grow = 'declares\('
target = 2
in = ["src/**"]
'''
    a = {"ci-marks.toml": cfg, "src/main": "declares(a)\n"}
    b = {**a, "src/main": "declares(a)\ndeclares(b)\n"}
    assert (report(a)["adapters"]["count"], report(a)["adapters"]["target"]) == (1, 2)
    assert not report(a)["adapters"]["when_true"] and report(b)["adapters"]["when_true"]
    assert ci.pr_findings(a, b) == ([], [])
    assert "R2" in ci.pr_findings(b, a)[0][0]
    assert ci.pr_findings(a, {**a, "src/main": "", "src/other": "declares(a)\n"}) == ([], [])
    assert "R3" in ci.pr_findings(a, {"src/main": "declares(a)\n"})[0][0]
    assert ci.pr_findings(a, {"src/main": b["src/main"]}) == ([], [])


def test_r6_only_added_or_changed_lines_inside_overdue_scope():
    old = MARK.format("by=2027-01-01") + "protected\n# CI-MARK-END example\noutside\n"
    base = {"x.py": old}
    changed = {"x.py": old.replace("protected", "new")}
    assert "R6" in ci.pr_findings(base, changed, today=TODAY)[0][0]
    assert ci.pr_findings(base, changed, "CI-Mark-Exempt: example emergency", TODAY) == ([], ["example"])
    assert ci.pr_findings(base, {"x.py": old.replace("outside", "new")}, today=TODAY) == ([], [])
    assert ci.pr_findings(base, {"x.py": "outside\n"}, today=TODAY) == ([], [])
    assert ci.pr_findings(base, changed, today=dt.date(2027, 1, 1)) == ([], [])
    versioned = {path: text.replace("2027-01-01", "version:1.2.3") for path, text in base.items()}
    new = {"x.py": versioned["x.py"].replace("protected", "updated")}
    assert "R6" in ci.pr_findings(versioned, new, today=TODAY, version=future.version_key("1.2.3"))[0][0]


def test_future_result_needs_exact_evidence():
    assert future.future_argv("cargo test -- --exact {name}", "module::test_new")[-1] == "module::test_new"
    assert future.future_result("x", 0, "running 0 tests\ntest result: ok.") == "not_run"
    assert future.future_result("x", 0, "test y ... ok\n") == "not_run"
    assert future.future_result("x", 0, "test x ... ok\ntest y ... ok\n") == "not_run"
    assert future.future_result("x", 0, "test x ... ignored\n") == "not_run"
    assert future.future_result("x", 1, "running 1 test\ntest x ... FAILED\n") == "fail"
    assert future.future_result("x", 0, "running 1 test\ntest x ... ok\n") == "pass"


def test_exact_commit_future_report_and_release(tmp_path):
    env = {key: value for key, value in os.environ.items()
           if not key.startswith("GIT_") and key != "CI_MARKS_FUTURE"}

    def git(*args):
        return subprocess.check_output(["git", "-c", "user.name=CI", "-c", "user.email=ci@invalid",
                                        "-c", "commit.gpgsign=false", *args], cwd=tmp_path, env=env, text=True).strip()

    def commit():
        git("add", ".")
        git("commit", "-m", "fixture")
        return git("rev-parse", "HEAD")

    def run(*args):
        return subprocess.run([sys.executable, ci.__file__, *args], cwd=tmp_path, env=env,
                              capture_output=True, text=True)

    def verify(expected, ready):
        result = run("future")
        assert result.returncode == 0, result.stderr
        data = json.loads(result.stdout)
        assert data["commit"] == git("rev-parse", "HEAD")
        assert data["future_tests"] == {"test_future.FutureTest.test_ready": expected}
        assert data["marks"][0]["when_true"] is ready
        print(f"future={expected}, when_true={str(ready).lower()}")

    git("init", "-q")
    manifest = tmp_path / "ci-marks.toml"
    manifest.write_text(f'''
[future]
run = "{sys.executable} -B -m unittest -v {{name}}"
[version]
file = "VERSION"
pattern = '^(.+)$'
''')
    (tmp_path / "VERSION").write_text("1.2.3\n")
    test = tmp_path / "test_future.py"
    test.write_text(MARK.format("when=test:test_future.FutureTest.test_ready by=version:1.2.3") + '''
import os
import unittest

class FutureTest(unittest.TestCase):
    @unittest.skipUnless(os.environ.get("CI_MARKS_FUTURE") == "1", "CI-MARK example")
    def test_ready(self):
        self.assertTrue(False)
''')
    base = commit()
    verify("fail", False)
    assert run("release", "v1.2.2").returncode == 0
    assert run("release", "v1.2.3-rc.1").returncode == 0
    assert run("release", "v1.2.3").returncode == 1
    assert run("release").returncode == 1
    print("release v1.2.3: refused")
    (tmp_path / "unrelated").write_text("new\n")
    commit()
    assert run("pr", base).returncode == 0
    assert json.loads(run("scan", "--json").stdout)["future_tests"] == {}
    print("unrelated PR: green; scan did not run future tests")
    test.write_text(test.read_text().replace("assertTrue(False)", "assertTrue(True)"))
    commit()
    verify("pass", True)
    manifest.write_text(manifest.read_text().replace("-m unittest -v {name}", "-c pass {name}"))
    commit()
    verify("not_run", False)


def test_full_main_job_is_advisory_and_not_a_pr_job():
    root = Path(__file__).resolve().parents[2]
    text = (root / ".github/workflows/fleet-session.yml").read_text()
    job = text.split("\n  future-ci-marks:\n", 1)[1].split("\n  rust-fast:\n", 1)[0]
    assert "github.ref == 'refs/heads/main'" in job
    assert "github.event_name == 'push'" in job
    assert "continue-on-error: true" in job
    assert "ci_marks.py future" in job
    assert "needs: future-ci-marks" not in text
    assert "ci_marks.py future" not in (root / ".github/workflows/arch-guard.yml").read_text()
