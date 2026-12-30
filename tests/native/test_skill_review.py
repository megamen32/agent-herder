import json
import os
import sqlite3
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/skill_review"))
import importlib.util

spec = importlib.util.spec_from_file_location("skill_review_main", Path(__file__).resolve().parents[2] / "scripts/skill_review/__main__.py")
review = importlib.util.module_from_spec(spec)
spec.loader.exec_module(review)


def test_window_and_project_are_pure():
    assert review.window(1000, 1) == (-86399000, 1000)
    projects = [{"name": "alpha", "folder": "/x/alpha"}]
    assert review.project_for("/x/alpha/sub", projects) == "/x/alpha"
    assert review.project_for("/x/other", projects) is None


def test_hits_and_stable_id_are_pure():
    assert review.skill_hits({"name": "skill", "input": {"name": "alpha"}}, {"alpha"}) == {"alpha"}
    assert review.skill_hits("alpha is useful", {"alpha"}) == set()
    assert review.stable_id(["b", "a"], "off", None) == review.stable_id(["a", "b"], "off", None)


def test_decision_rules_are_conservative():
    data = {"now": 100_000_000_000, "skills": [{"name": "old", "description": ""}, {"name": "new", "firstSeenMs": 99_000_000_000}], "projects": [], "kept": {}}
    stats = {"uses": {"old": 0}, "chats": {}, "projects": {}, "last": {}}
    proposals, kept = review.decide(data, stats, True, 35, "")
    assert proposals[0]["skills"] == ["old"]
    assert kept[0]["name"] == "new"


def make_sources(root):
    now = 1_800_000_000_000
    db_path = root / ".local/share/opencode/opencode.db"
    db_path.parent.mkdir(parents=True)
    db = sqlite3.connect(db_path)
    db.executescript("CREATE TABLE session_v2 (id TEXT, time_created INT, directory TEXT); CREATE TABLE session_message (session_id TEXT, data TEXT);")
    db.execute("INSERT INTO session_v2 VALUES ('s1', ?, '/work/alpha')", (now - 1000,))
    db.execute("INSERT INTO session_message VALUES ('s1', ?)", (json.dumps({"tool": "skill", "name": "unused"}),))
    db.commit(); db.close()
    folder = root / ".codex/sessions"; folder.mkdir(parents=True)
    (folder / "rollout-s2.jsonl").write_text(json.dumps({"cwd": "/work/alpha", "created_at_ms": now - 900, "tool": "skill", "name": "unused"}) + "\n")
    return now


def test_command_reads_both_sources_and_outputs_json(tmp_path):
    now = make_sources(tmp_path)
    payload = {"now": now, "skills": [{"name": "unused", "description": ""}, {"name": "never", "description": ""}], "projects": [{"name": "alpha", "folder": "/work/alpha"}], "kept": {}}
    env = {**os.environ, "HOME": str(tmp_path)}
    result = subprocess.run([sys.executable, "-m", "skill_review", "--days", "35"], input=json.dumps(payload), text=True, capture_output=True, env=env, cwd=Path(__file__).parents[2] / "scripts")
    assert result.returncode == 0, result.stderr
    report = json.loads(result.stdout)
    assert report["read"] == {"opencode": 1, "codex": 1, "skippedReviews": 0, "failed": []}
    assert report["proposals"][0]["skills"] == ["never"]


def test_unreadable_source_makes_no_proposal(tmp_path):
    payload = {"now": 1_800_000_000_000, "skills": [{"name": "never", "description": ""}], "projects": [], "kept": {}}
    env = {**os.environ, "HOME": str(tmp_path)}
    result = subprocess.run([sys.executable, "-m", "skill_review"], input=json.dumps(payload), text=True, capture_output=True, env=env, cwd=Path(__file__).parents[2] / "scripts")
    report = json.loads(result.stdout)
    assert report["proposals"] == []
    assert "opencode" in report["read"]["failed"]
