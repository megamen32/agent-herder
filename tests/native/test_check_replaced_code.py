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
