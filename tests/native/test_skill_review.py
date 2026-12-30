import json
import os
import sqlite3
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

from skill_review.decision import decide, stable_id, window
from skill_review.reading import combine, project_for, read_codex, read_opencode, skill_hits


DAY = 86_400_000


def source(root, name, text, mtime):
    path = root / "skills" / name / "SKILL.md"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    os.utime(path, (mtime / 1000, mtime / 1000))
    return str(path)


def test_pure_window_project_and_stable_id():
    assert window(1000, 1) == (-86_399_000, 1000)
    projects = [{"name": "alpha", "folder": "/work/alpha"}]
    assert project_for("/work/alpha/sub", projects) == "/work/alpha"
    assert project_for("/work/other", projects) is None
    assert stable_id(["b", "a"], "off", None) == stable_id(["a", "b"], "off", None)


def test_skill_hits_accepts_tool_calls_and_skill_paths_only():
    names = {"alpha", "beta"}
    assert skill_hits({"id": "alpha"}, names, "skill") == {"alpha"}
    assert skill_hits({"command": "cat /skills/beta/SKILL.md"}, names, "exec") == {"beta"}
    assert skill_hits({"output": "read /skills/alpha/SKILL.md"}, names, "exec") == {"alpha"}
    assert skill_hits("alpha is useful", names, "exec") == set()


def test_decide_pure_rules_keep_project_off_and_pack():
    now = 1_800_000_000_000
    projects = [{"name": "alpha", "folder": "/work/alpha"}, {"name": "beta", "folder": "/work/beta"}]
    skills = [
        {"name": "two-chats", "description": "", "source": "two"},
        {"name": "project-use", "description": "", "source": "project"},
        {"name": "unused-project", "description": "For alpha release", "source": "unused"},
        {"name": "claude-only", "description": "Claude app tool", "source": "claude"},
        {"name": "unknown", "description": "General helper", "source": "unknown"},
        {"name": "pack-a", "description": "Claude app", "source": "pack-a", "pack": "p"},
        {"name": "pack-b", "description": "Hermes", "source": "pack-b", "pack": "p"},
    ]
    stats = {
        "uses": {"two-chats": 2, "project-use": 3},
        "chats": {"two-chats": {"c1", "c2"}, "project-use": {"c3", "c4", "c5"}},
        "projects": {"project-use": {"/work/alpha"}},
        "unknown_projects": {"two-chats": 0, "project-use": 0},
        "last": {"project-use": now - DAY},
    }
    sources = {skill["name"]: {"ok": True, "text": "", "mtimeMs": now - 30 * DAY} for skill in skills}
    data = {"now": now, "skills": skills, "projects": projects, "kept": {}}
    proposals, kept = decide(data, stats, sources, True, 35, "")
    by_name = {item["skills"][0]: item for item in proposals}
    assert by_name["project-use"]["do"] == "project"
    assert by_name["project-use"]["chats"] == 3
    assert "unused-project" not in by_name
    assert by_name["project-use"]["uses"] == 3
    assert by_name["claude-only"]["reason"] == "Сделан для приложения Claude"
    assert "pack-a" in by_name and "pack-b" not in by_name
    assert all(item["skills"] != ["pack-a", "pack-b"] for item in proposals)
    assert {item["name"] for item in kept} >= {"two-chats", "unknown"}


def test_decide_pure_conservative_edges():
    now = 1_800_000_000_000
    projects = [{"name": "alpha", "folder": "/work/alpha"}, {"name": "beta", "folder": "/work/beta"}]
    skills = [
        {"name": "recent", "description": "General", "source": "recent"},
        {"name": "messages", "description": "Messages to people", "source": "messages"},
        {"name": "multi-project", "description": "", "source": "multi"},
        {"name": "unknown-folder", "description": "", "source": "unknown-folder"},
        {"name": "project-deploy", "description": "Claude app alpha deploy", "source": "project-deploy"},
        {"name": "already-off", "description": "", "source": "already-off", "enabled": False},
    ]
    stats = {
        "uses": {"multi-project": 3, "unknown-folder": 3},
        "chats": {"multi-project": {"a", "b", "c"}, "unknown-folder": {"d", "e", "f"}},
        "projects": {"multi-project": {"/work/alpha", "/work/beta"}},
        "unknown_projects": {"multi-project": 0, "unknown-folder": 3},
        "last": {},
    }
    sources = {skill["name"]: {"ok": True, "text": "", "mtimeMs": now - 30 * DAY} for skill in skills}
    sources["recent"]["mtimeMs"] = now - DAY
    data = {"now": now, "skills": skills, "projects": projects, "kept": {}}
    proposals, kept = decide(data, stats, sources, True, 35, "")
    proposal_names = {item["skills"][0] for item in proposals}
    kept_names = {item["name"] for item in kept}
    assert "project-deploy" in proposal_names and next(item for item in proposals if item["skills"] == ["project-deploy"])["do"] == "project"
    assert {"recent", "messages", "multi-project", "unknown-folder", "already-off"} <= kept_names


def make_opencode(root, now):
    db_path = root / ".local/share/opencode/opencode.db"
    db_path.parent.mkdir(parents=True)
    db = sqlite3.connect(db_path)
    db.executescript(
        """
        CREATE TABLE session_v2 (id TEXT, directory TEXT, time_created INTEGER);
        CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER,
            type TEXT, time_created INTEGER, data TEXT);
        CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT,
            time_created INTEGER, data TEXT);
        """
    )
    db.execute("INSERT INTO session_v2 VALUES ('oc-new', '/work/alpha', ?)", (now - DAY,))
    db.execute(
        "INSERT INTO session_part VALUES ('m1', 'oc-new', 0, 'tool', ?, ?)",
        (now - 1_000, json.dumps({"name": "skill", "state": {"input": {"id": "alpha"}}})),
    )
    db.execute("INSERT INTO session_v2 VALUES ('oc-old', '/work/alpha', ?)", (now - 2 * DAY,))
    db.execute(
        "INSERT INTO session_message VALUES ('m2', 'oc-old', 'shell', ?, ?)",
        (now - 2_000, json.dumps({"command": "cat /skills/alpha/SKILL.md", "output": "ignored"})),
    )
    db.execute(
        "INSERT INTO session_message VALUES ('m3', 'oc-old', 'assistant', ?, ?)",
        (now - 3_000, json.dumps({"text": "instructions mention /skills/beta/SKILL.md"})),
    )
    db.commit()
    db.close()
    return db_path


def make_codex(root, now):
    folder = root / ".codex/sessions"
    folder.mkdir(parents=True)
    path = folder / "rollout-made-up.jsonl"
    records = [
        {"timestamp": "2026-12-29T00:00:00Z", "type": "session_meta", "payload": {"cwd": "/work/beta"}},
        {"timestamp": "2026-12-29T00:01:00Z", "type": "response_item", "payload": {"type": "custom_tool_call", "name": "exec", "input": "cat /skills/beta/SKILL.md"}},
        {"timestamp": "2026-12-29T00:01:01Z", "type": "response_item", "payload": {"type": "function_call_output", "output": "cat /skills/alpha/SKILL.md"}},
        {"timestamp": "2026-12-29T00:01:02Z", "type": "response_item", "payload": {"type": "message", "instructions": "all skills /skills/alpha/SKILL.md"}},
    ]
    path.write_text("".join(json.dumps(record) + "\n" for record in records))
    return folder


def test_readers_use_real_record_shapes_and_ignore_outputs(tmp_path):
    now = 1_798_560_000_000
    make_opencode(tmp_path, now)
    make_codex(tmp_path, now)
    projects = [{"name": "alpha", "folder": "/work/alpha"}, {"name": "beta", "folder": "/work/beta"}]
    oc, oc_chats, oc_ok = read_opencode(tmp_path / ".local/share/opencode/opencode.db", {"alpha", "beta"}, now - 35 * DAY, now, projects)
    cx, cx_chats, cx_ok = read_codex(tmp_path / ".codex/sessions", {"alpha", "beta"}, now - 35 * DAY, now, projects)
    stats, chats = combine([(oc, oc_chats), (cx, cx_chats)])
    assert oc_ok and cx_ok
    assert len(oc_chats) == 2
    assert len(cx_chats) == 1
    assert stats["uses"]["alpha"] == 2
    assert stats["uses"]["beta"] == 1
    assert stats["projects"]["alpha"] == {"/work/alpha"}
    assert stats["projects"]["beta"] == {"/work/beta"}
    assert chats == oc_chats | cx_chats


def test_command_reads_sources_and_keeps_proof_when_one_journal_is_unreadable(tmp_path):
    now = 1_798_560_000_000
    source_path = source(tmp_path, "alpha", "Alpha skill", now - 30 * DAY)
    make_codex(tmp_path, now)
    payload = {
        "now": now,
        "skills": [{"name": "alpha", "description": "", "source": source_path}, {"name": "unknown", "description": "", "source": source_path}],
        "projects": [{"name": "alpha", "folder": "/work/alpha"}],
        "kept": {},
    }
    env = {**os.environ, "HOME": str(tmp_path)}
    result = subprocess.run([sys.executable, "-m", "skill_review", "--days", "35"], input=json.dumps(payload), text=True, capture_output=True, env=env, cwd=Path(__file__).parents[2] / "scripts")
    assert result.returncode == 0, result.stderr
    report = json.loads(result.stdout)
    assert "opencode" in report["read"]["failed"]
    assert report["proposals"] == []
    assert {item["name"] for item in report["kept"]} == {"alpha", "unknown"}
