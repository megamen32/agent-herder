import datetime
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import check_replaced_code as check  # noqa: E402


def test_added_line_to_replaced_path_is_blocked_and_deletion_is_allowed():
    manifest = {"paths": [{"old": "src/old.ts", "replacement": "src/new.rs", "remove_after": "2099-01-01"}]}
    assert check.findings(manifest, ["+new line"], "src/old.ts", datetime.date(2026, 1, 1)) == [
        "added code in src/old.ts; use src/new.rs"
    ]
    assert check.findings(manifest, ["-old line"], "src/old.ts", datetime.date(2026, 1, 1)) == []


def test_expired_replaced_path_is_blocked_until_removed():
    manifest = {"paths": [{"old": "src/old.ts", "replacement": "src/new.rs", "remove_after": "2025-01-01"}]}
    assert check.expired_paths(manifest, ["src/old.ts"], datetime.date(2026, 1, 1)) == [
        "src/old.ts remains after 2025-01-01; use src/new.rs"
    ]


def test_new_disabled_setting_names_the_replacement():
    manifest = {"disabled_features": [{"setting": "new_feature_enabled", "replacement": "src/new.rs"}]}
    assert check.findings(manifest, ["+new_feature_enabled = false"], "config.toml", datetime.date(2026, 1, 1)) == [
        "new_feature_enabled is added disabled; use src/new.rs"
    ]

def test_cli_blocks_an_added_old_line_allows_deletion_and_checks_expiry(tmp_path):
    import json
    import os
    import subprocess
    script = Path(__file__).resolve().parents[2] / "scripts" / "check_replaced_code.py"
    env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    def git(*args):
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args], cwd=tmp_path, check=True, env=env)
    git("init", "-q")
    (tmp_path / "old.ts").write_text("old\n")
    (tmp_path / "manifest.json").write_text(json.dumps({"paths": [{"old": "old.ts", "replacement": "new.rs", "remove_after": "2099-01-01"}]}))
    git("add", ".")
    git("commit", "-qm", "base")
    (tmp_path / "old.ts").write_text("old\nnew edit\n")
    blocked = subprocess.run([sys.executable, str(script), "--manifest", "manifest.json", "--base", "HEAD", "--today", "2026-01-01"], cwd=tmp_path, env=env, text=True, capture_output=True)
    assert blocked.returncode == 1 and "use new.rs" in blocked.stdout
    (tmp_path / "old.ts").write_text("")
    allowed = subprocess.run([sys.executable, str(script), "--manifest", "manifest.json", "--base", "HEAD", "--today", "2026-01-01"], cwd=tmp_path, env=env, text=True, capture_output=True)
    assert allowed.returncode == 0
    manifest = {"paths": [{"old": "old.ts", "replacement": "new.rs", "remove_after": "2025-01-01"}]}
    (tmp_path / "manifest.json").write_text(json.dumps(manifest))
    expired = subprocess.run([sys.executable, str(script), "--manifest", "manifest.json", "--today", "2026-01-01"], cwd=tmp_path, env=env, text=True, capture_output=True)
    assert expired.returncode == 1 and "remains after" in expired.stdout
