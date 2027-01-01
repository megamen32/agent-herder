import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import check_replaced_code as check  # noqa: E402


def test_version_and_path_findings():
    entries = [{"old": "old.ts", "replacement": "new.rs", "remove_in": "1283"}]
    assert check.version_key("dev") is None
    assert check.version_key("v0.4.0-rc.1") < check.version_key("v0.4.0")
    assert check.path_findings(entries, {"old.ts"}, {"old.ts"}, (1282,)) == (
        ["added code in old.ts; use new.rs"], [])
    assert check.path_findings(entries, set(), {"old.ts"}, (1283,)) == (
        [], ["old.ts is still present at removal version 1283; use new.rs"])


def test_diff_parsers():
    assert check.added_paths("2\t0\tfile name.ts\0" "0\t1\told.ts\0") == {"file name.ts"}
    assert check.switch('flag.Bool("enable-foo", false, "help")') == ("enable-foo", True)
    assert check.switch("pub const ENABLE_FOO: bool = false;") == ("ENABLE_FOO", True)
    assert check.switch("not_a_feature_counter = 0") is None
    patch = ("diff --git a/config.toml b/config.toml\n--- a/config.toml\n+++ b/config.toml\n"
             "@@ -1 +1,2 @@\n-enable_existing = true\n+enable_existing = false\n"
             "+new_feature_enabled = false\n")
    assert check.disabled_switches(patch) == [
        "config.toml: new setting new_feature_enabled defaults off; ship it on or remove it"]
    assert check.disabled_switches(patch.replace("config.toml", "tests/config.toml")) == []


def test_emergency_uses_only_a_nonempty_line_in_the_pr_body():
    assert check.emergency_reason({"body": "Replaced-code emergency: not a PR"}) is None
    assert check.emergency_reason({"pull_request": {"body": "Replaced-code emergency:\nNext line"}}) is None
    assert check.emergency_reason({"pull_request": {"body": "Replaced-code emergency: restore service"}}) == "restore service"


def test_pr_contract(tmp_path):
    import json
    import os
    import subprocess

    script = Path(check.__file__)
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    event = tmp_path / "event.json"
    env["GITHUB_EVENT_PATH"] = str(event)

    def git(*args):
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid",
                        *args], cwd=tmp_path, env=env, check=True)

    def run(body="", version="v0.3.0"):
        event.write_text(json.dumps({"pull_request": {"body": body}}))
        return subprocess.run([sys.executable, str(script), "--base", "HEAD",
                               "--version", version], cwd=tmp_path, env=env,
                              text=True, capture_output=True)

    git("init", "-q")
    (tmp_path / "docs").mkdir()
    (tmp_path / "docs/replaced-code.json").write_text(json.dumps({"paths": [
        {"old": "old.ts", "replacement": "new.rs", "remove_in": "v0.4.0"}]}))
    old = tmp_path / "old.ts"
    old.write_text("first\nsecond\n")
    config = tmp_path / "config.toml"
    config.write_text("existing_enabled = false\n")
    git("add", ".")
    git("commit", "-qm", "base")
    old.write_text("first\nsecond\n++new\n")
    denied = run()
    assert denied.returncode == 1 and "use new.rs" in denied.stdout, denied
    assert "blocked_paths=1" in denied.stdout
    override = run("Replaced-code emergency: repair broken compatibility")
    assert override.returncode == 0 and "emergency_paths=1" in override.stdout
    assert run("Replaced-code emergency:\n").returncode == 1
    old.write_text("first\n")
    assert run().returncode == 0
    due = run(version="v0.4.0")
    assert due.returncode == 1 and "v0.4.0" in due.stdout
    old.unlink()
    assert run(version="v0.4.0").returncode == 0
    config.write_text("existing_enabled = false\nfresh_feature_enabled = false\n")
    disabled = run("Replaced-code emergency: repair legacy")
    assert disabled.returncode == 1 and "fresh_feature_enabled" in disabled.stdout
