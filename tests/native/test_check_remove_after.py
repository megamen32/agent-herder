import datetime
import os
import subprocess
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "check_remove_after.py"
sys.path.insert(0, str(SCRIPT.parent))
import check_remove_after as check  # noqa: E402

TODAY = datetime.date(2027, 3, 1)


def test_parse_date_accepts_only_a_full_iso_date():
    assert check.parse_date("2027-03-01") == TODAY
    assert [check.parse_date(text) for text in ("", "soon", "20270301", "2027-02-30")] == [None] * 4


def test_status_changes_the_day_after_the_date():
    dates = ("2027-02-28", "2027-03-01", "2027-03-15", "2027-03-16", "v2")
    assert [check.status(date, TODAY) for date in dates] == ["expired", "soon", "soon", "ok", "invalid"]


def test_findings_report_only_marks_that_need_attention():
    old, fresh = "a.rs:1:// REMOVE_AFTER(2027-01-01): old", "b.py:2:# REMOVE_AFTER(2028-01-01): new"
    assert check.findings([old, fresh, "c.py:3:nothing"], TODAY) == [("expired", old)]


def test_a_mark_without_a_closing_parenthesis_is_reported():
    line = "a.rs:1:// REMOVE_AFTER(2027-01-01: use New"
    assert check.findings([line], TODAY) == [("invalid", line)]


def test_a_date_kept_as_data_follows_the_same_rules():
    old = 'a.rs:1:        remove_after: "2027-01-01",'
    const = 'a.rs:2:pub const NAMES_REMOVE_AFTER: &str = "2027-02-28";'
    vague = 'a.rs:3:        remove_after: "later",'
    other = ['a.rs:4:    pub remove_after: &\'static str,', 'a.rs:5:{"removed_after":"2020-01-01"}',
             'a.rs:6:"removed_after": NAMES_REMOVE_AFTER,']
    assert check.findings([old, const, vague, *other], TODAY) == [
        ("expired", old), ("expired", const), ("invalid", vague)]


def test_a_warning_alone_does_not_fail():
    assert not check.failed([("soon", "a")])
    assert check.failed([("soon", "a"), ("invalid", "b")])


def test_command_blocks_an_expired_mark_in_a_real_repository(tmp_path):
    def run(*args, **extra):
        return subprocess.run([sys.executable, str(SCRIPT), *args], cwd=tmp_path, capture_output=True,
                              text=True, env={**env, **extra})
    env = {key: value for key, value in os.environ.items()
           if not key.startswith("GIT_") and key != "REMOVE_AFTER_OK"}
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True, env=env)
    (tmp_path / "README.md").write_text("REMOVE_AFTER(2020-01-01): example\n")
    (tmp_path / "old.go").write_text("// REMOVE_AFTER(2999-01-01): use New\n")
    subprocess.run(["git", "add", "."], cwd=tmp_path, check=True, env=env)
    assert run().returncode == 0
    (tmp_path / "old.go").write_text("// REMOVE_AFTER(2020-01-01): use New\n")
    blocked = run()
    assert blocked.returncode == 1 and "expired: old.go:1:" in blocked.stdout
    assert run(REMOVE_AFTER_OK="1").returncode == 0
    (tmp_path / "old.go").write_text('const OLD_NAMES_REMOVE_AFTER = "2020-01-01"\n')
    blocked = run()
    assert blocked.returncode == 1 and "expired: old.go:1:" in blocked.stdout


def test_a_named_commit_is_checked_instead_of_the_working_tree(tmp_path):
    env = {key: value for key, value in os.environ.items()
           if not key.startswith("GIT_") and key != "REMOVE_AFTER_OK"}

    def git(*args):
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
                       cwd=tmp_path, check=True, env=env)
    git("init", "-q")
    (tmp_path / "old.go").write_text("// REMOVE_AFTER(2020-01-01): use New\n")
    git("add", ".")
    git("commit", "-qm", "old")
    (tmp_path / "old.go").write_text("clean\n")
    codes = [subprocess.run([sys.executable, str(SCRIPT), *args], cwd=tmp_path, env=env,
                            capture_output=True).returncode for args in ((), ("HEAD",))]
    assert codes == [0, 1]


def test_a_failed_search_warns_and_does_not_block(tmp_path):
    env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True, env=env)
    result = subprocess.run([sys.executable, str(SCRIPT), "no-such-commit"], cwd=tmp_path, env=env,
                            capture_output=True, text=True)
    assert result.returncode == 0
    assert "warning: REMOVE_AFTER marks were not checked" in result.stdout
