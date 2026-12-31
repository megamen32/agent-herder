//! One pass over journals of the real shapes, in a folder of its own.
use super::*;
use serde_json::{Value, json};
use std::fs;

const NOW: i64 = 1_798_560_000_000;

fn codex(home: &Path) {
    let line = |kind: &str, at: &str, payload: Value| json!({"timestamp": at, "type": kind, "payload": payload}).to_string();
    let folder = home.join(".codex/sessions/2026/12");
    fs::create_dir_all(&folder).unwrap();
    let lines = [
        line("session_meta", "2026-12-29T00:00:00Z", json!({"cwd": "/work/beta"})),
        line("response_item", "2026-12-29T00:01:00Z", json!({"type": "custom_tool_call", "name": "exec", "input": "exec({cmd:`cat /skills/beta/SKILL.md`})"})),
        line("response_item", "2026-12-29T00:01:01Z", json!({"type": "function_call_output", "output": "cat /skills/alpha/SKILL.md"})),
        line("response_item", "2026-12-29T00:01:02Z", json!({"type": "message", "text": "all: /skills/alpha/SKILL.md"})),
        line("response_item", "2026-01-29T00:01:00Z", json!({"type": "function_call", "name": "exec", "arguments": "cat /skills/alpha/SKILL.md"})),
    ];
    fs::write(folder.join("rollout-one.jsonl"), lines.join("\n")).unwrap();
}

fn opencode(home: &Path) {
    let folder = home.join(".local/share/opencode");
    fs::create_dir_all(&folder).unwrap();
    let db = rusqlite::Connection::open(folder.join("opencode.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE session_v2 (id TEXT, directory TEXT);
         CREATE TABLE session_part (session_id TEXT, type TEXT, time_created INTEGER, data TEXT);
         CREATE TABLE session_message (session_id TEXT, type TEXT, time_created INTEGER, data TEXT);
         INSERT INTO session_v2 VALUES ('new', '/work/alpha/sub'), ('old', '/work/alpha');",
    )
    .unwrap();
    let add = |table: &str, chat: &str, kind: &str, data: Value| {
        db.execute(&format!("INSERT INTO {table} VALUES (?1, ?2, ?3, ?4)"), (chat, kind, NOW - 1_000, data.to_string())).unwrap();
    };
    add("session_part", "new", "tool", json!({"name": "skill", "state": {"input": {"id": "alpha"}, "output": "/skills/beta/SKILL.md"}}));
    add("session_message", "old", "shell", json!({"command": "cat /skills/alpha/SKILL.md", "output": "ignored"}));
    let nested = json!({"type": "tool", "name": "skill", "state": {"input": {"id": "alpha"}, "output": "/skills/beta/SKILL.md"}});
    add("session_message", "nested", "assistant", json!({"content": [{"type": "text", "text": "/skills/beta/SKILL.md"}, nested]}));
    add("session_message", "old", "assistant", json!({"text": "instructions mention /skills/beta/SKILL.md"}));
}

fn report(home: &Path) -> Value {
    let request = json!({
        "now": NOW,
        "skills": [{"name": "alpha", "harness": "opencode", "description": "x"}, {"name": "beta", "harness": "codex", "description": "x"}],
        "projects": [{"name": "alpha", "folder": "/work/alpha"}, {"name": "beta", "folder": "/work/beta"}],
    });
    serde_json::from_str(&run(&request.to_string(), "35", home).unwrap()).unwrap()
}

#[test]
fn both_journals_are_read_and_only_calls_count() {
    let home = tempfile::tempdir().unwrap();
    codex(home.path());
    opencode(home.path());
    let report = report(home.path());
    assert_eq!(report["read"], json!({"opencode": 3, "codex": 1, "skippedReviews": 0, "failed": []}));
    assert_eq!(report["kept"], json!([{"name": "alpha", "reason": "Открывали, 3 чата"}, {"name": "beta", "reason": "Открывали, 1 чат"}]));
}

#[test]
fn a_missing_journal_is_named() {
    let home = tempfile::tempdir().unwrap();
    codex(home.path());
    assert_eq!(report(home.path())["read"]["failed"], json!(["opencode"]));
    assert!(run("{}", "0", home.path()).is_err());
}
