import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import check_replaced_code as check  # noqa: E402


def test_version_and_path_findings():
    entries = [{"old": "old.ts", "replacement": "new.rs", "remove_in": "1283"}]
    assert check.version_key("dev") is None
    assert check.version_key("v0.4.0-rc.1") < check.version_key("v0.4.0")
    assert check.path_findings(entries, {"old.ts"}, (1282,)) == []
    assert check.path_findings(entries, {"old.ts"}, (1283,)) == [
        "old.ts is still present at removal version 1283; use new.rs"]


def test_release_contract(tmp_path):
    import json
    import subprocess

    manifest = tmp_path / "replaced-code.json"
    manifest.write_text(json.dumps({"paths": [
        {"old": "old.ts", "replacement": "new.rs", "remove_in": "v0.4.0"}]}))
    old = tmp_path / "old.ts"
    old.write_text("first\nsecond\n")

    def run(version):
        return subprocess.run([sys.executable, check.__file__, "--expiry-only", "--manifest",
                               str(manifest), "--version", version], cwd=tmp_path,
                              text=True, capture_output=True)

    assert run("v0.3.0").returncode == 0
    due = run("v0.4.0")
    assert due.returncode == 1 and "v0.4.0; use new.rs" in due.stdout
    old.unlink()
    assert run("v0.4.0").returncode == 0
