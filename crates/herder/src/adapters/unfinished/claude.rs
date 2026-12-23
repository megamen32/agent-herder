//! Claude Code keeps a to-do list only in the transcript of its session: `TodoWrite`
//! replaces the list, `TaskCreate` and `TaskUpdate` change one item of it.
use super::{Read, sqlite};
use crate::domain::unfinished::{Evidence, Todo};
use serde_json::Value;
use std::{
    collections::HashSet,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Only the latest transcripts are read, so the time of a read does not grow with the history.
const NEWEST: usize = 300;
const TITLES: [&str; 2] = ["customTitle", "aiTitle"];

/// Every `~/.claude*` folder is one Claude Code profile.
pub(super) fn read(home: &Path) -> Read {
    let mut transcripts = Vec::new();
    for profile in entries(home)? {
        let name = profile.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if name == ".claude" || name.starts_with(".claude-") {
            for project in entries(&profile.join("projects"))? {
                transcripts.extend(entries(&project)?.into_iter().filter_map(dated));
            }
        }
    }
    let mut found = Vec::new();
    for path in newest(transcripts) {
        match std::fs::read(&path) {
            Ok(bytes) => found.extend(session(&String::from_utf8_lossy(&bytes))),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(sqlite::unreadable(e)),
        }
    }
    Ok(found)
}

/// The entries of a folder; a missing folder or a plain file has none.
fn entries(folder: &Path) -> Result<Vec<PathBuf>, &'static str> {
    match std::fs::read_dir(folder) {
        Ok(entries) => Ok(entries.filter_map(|e| Some(e.ok()?.path())).collect()),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(vec![]),
        Err(e) => Err(sqlite::unreadable(e)),
    }
}

/// A transcript with its real path, so a profile that links to another is not read twice.
fn dated(path: PathBuf) -> Option<(SystemTime, PathBuf)> {
    path.extension().filter(|e| *e == "jsonl")?;
    Some((path.metadata().ok()?.modified().ok()?, path.canonicalize().ok()?))
}

fn newest(mut transcripts: Vec<(SystemTime, PathBuf)>) -> Vec<PathBuf> {
    transcripts.sort_by(|a, b| b.cmp(a));
    transcripts.dedup();
    transcripts.into_iter().take(NEWEST).map(|(_, path)| path).collect()
}

#[derive(Default)]
struct Item {
    /// The call that made the item; its result tells the number of the item.
    call: String,
    number: Option<String>,
    todo: Todo,
}

/// The number in "Task #7 created successfully: …".
fn number(result: &Value) -> Option<String> {
    let text = result.as_str().or_else(|| result[0]["text"].as_str())?;
    let digits: String = text.strip_prefix("Task #")?.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn apply(items: &mut Vec<Item>, block: &Value) {
    let input = &block["input"];
    match block["name"].as_str() {
        Some("TodoWrite") => {
            let Some(todos) = input["todos"].as_array() else { return };
            *items = todos
                .iter()
                .map(|t| Item {
                    todo: Todo { text: text(&t["content"]), status: text(&t["status"]) },
                    ..Item::default()
                })
                .collect();
        }
        Some("TaskCreate") => items.push(Item {
            call: text(&block["id"]),
            number: None,
            todo: Todo { text: text(&input["subject"]), status: "pending".into() },
        }),
        Some("TaskUpdate") => {
            let id = input["taskId"].as_str();
            if input["status"] == "deleted" {
                items.retain(|item| id.is_none() || item.number.as_deref() != id);
            } else if let Some(item) = items.iter_mut().find(|item| id.is_some() && item.number.as_deref() == id) {
                if let Some(status) = input["status"].as_str() {
                    item.todo.status = status.into();
                }
                if let Some(subject) = input["subject"].as_str() {
                    item.todo.text = subject.into();
                }
            }
        }
        _ if block["type"] == "tool_result" => {
            let call = block["tool_use_id"].as_str().unwrap_or_default();
            if let Some(item) = items.iter_mut().find(|item| !call.is_empty() && item.call == call) {
                item.number = number(&block["content"]);
            }
        }
        _ => {}
    }
}

/// The calls the harness refused: they changed nothing.
fn refused(rows: &[Value]) -> HashSet<&str> {
    rows.iter()
        .flat_map(blocks)
        .filter(|block| block["is_error"] == true)
        .filter_map(|block| block["tool_use_id"].as_str())
        .collect()
}

fn blocks(row: &Value) -> impl Iterator<Item = &Value> {
    row["message"]["content"].as_array().into_iter().flatten()
}

/// The list of one session, or nothing when its transcript has none. A damaged line is
/// skipped. Lines are parsed only when they can matter: most of a transcript is other text.
fn session(transcript: &str) -> Option<Evidence> {
    let mut items = Vec::new();
    let mut titles = [None, None];
    let mut found = Evidence::default();
    let matters = |line: &str| {
        ["\"TodoWrite\"", "\"TaskCreate\"", "\"TaskUpdate\"", "Task #", "\"aiTitle\"", "\"customTitle\"", "\"is_error\":true"]
            .iter()
            .any(|mark| line.contains(mark))
    };
    let parse = |line: &str| serde_json::from_str::<Value>(line).ok();
    let rows: Vec<Value> = transcript.lines().filter(|line| matters(line)).filter_map(parse).collect();
    let refused = refused(&rows);
    for row in &rows {
        for (title, key) in titles.iter_mut().zip(TITLES) {
            *title = row[key].as_str().map(str::to_owned).or(title.take());
        }
        if let Some(id) = row["sessionId"].as_str() {
            found.id = id.into();
        }
        found.cwd = row["cwd"].as_str().map(str::to_owned).or(found.cwd);
        for block in blocks(row).filter(|block| !block["id"].as_str().is_some_and(|id| refused.contains(id))) {
            apply(&mut items, block);
        }
    }
    if items.is_empty() || found.id.is_empty() {
        return None;
    }
    found.title = titles.into_iter().flatten().next().unwrap_or_default();
    found.todos = items.into_iter().map(|item| item.todo).collect();
    found.moved_at_ms = transcript
        .lines()
        .rev()
        .filter(|line| line.contains("\"timestamp\""))
        .filter_map(parse)
        .find_map(|row| chrono::DateTime::parse_from_rfc3339(row["timestamp"].as_str()?).ok())
        .map_or(0, |at| at.timestamp_millis());
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(id: &str, name: &str, input: Value) -> String {
        json!({"type": "assistant", "sessionId": "s", "cwd": "/w/shop", "timestamp": "1970-01-01T00:00:02Z",
            "message": {"content": [{"type": "tool_use", "id": id, "name": name, "input": input}]}})
        .to_string()
    }

    fn result(id: &str, content: Value) -> String {
        json!({"type": "user", "sessionId": "s", "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": content}]}})
        .to_string()
    }

    fn todos(lines: &[String]) -> Vec<(String, String)> {
        let found = session(&lines.join("\n")).map(|s| s.todos).unwrap_or_default();
        found.into_iter().map(|t| (t.text, t.status)).collect()
    }

    fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn the_last_whole_list_wins() {
        let write = |items: Value| call("t", "TodoWrite", json!({"todos": items}));
        let lines = [
            write(json!([{"content": "a", "status": "pending"}])),
            "{ a damaged line with \"TodoWrite\"".into(),
            write(json!([{"content": "a", "status": "completed"}, {"content": "b", "status": "in_progress"}])),
            call("t", "TodoWrite", json!({"todos": "refused"})),
        ];
        assert_eq!(todos(&lines), pairs(&[("a", "completed"), ("b", "in_progress")]));
        assert_eq!(todos(&[write(json!([]))]), []);
    }

    #[test]
    fn single_items_change_by_the_number_from_the_result() {
        let update = |input| call("u", "TaskUpdate", input);
        let lines = [
            call("t1", "TaskCreate", json!({"subject": "a"})),
            call("t2", "TaskCreate", json!({"subject": "b"})),
            call("t3", "TaskCreate", json!({"subject": "c"})),
            result("t2", json!("Task #2 created successfully: b")),
            result("t1", json!([{"type": "text", "text": "Task #1 created successfully: a"}])),
            update(json!({"taskId": "2", "status": "completed"})),
            update(json!({"taskId": "1", "subject": "A"})),
            update(json!({"taskId": "9", "status": "deleted"})),
            update(json!({"status": "deleted"})),
        ];
        assert_eq!(todos(&lines), pairs(&[("A", "pending"), ("b", "completed"), ("c", "pending")]));
        let deleted = [&lines[..], &[update(json!({"taskId": "1", "status": "deleted"}))]].concat();
        assert_eq!(todos(&deleted), pairs(&[("b", "completed"), ("c", "pending")]));
    }

    #[test]
    fn a_refused_call_changes_nothing() {
        let refusal = |id: &str| {
            json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": id, "is_error": true, "content": "Interrupted"}]}})
            .to_string()
        };
        let lines = [
            call("t1", "TaskCreate", json!({"subject": "a"})),
            result("t1", json!("Task #1 created successfully: a")),
            call("t2", "TaskCreate", json!({"subject": "never made"})),
            refusal("t2"),
            call("t3", "TaskUpdate", json!({"taskId": "1", "status": "completed"})),
            refusal("t3"),
            call("t4", "TodoWrite", json!({"todos": [{"content": "b", "status": "pending"}]})),
            refusal("t4"),
        ];
        assert_eq!(todos(&lines), pairs(&[("a", "pending")]));
    }

    #[test]
    fn the_session_is_described_by_its_own_lines() {
        let lines = [
            json!({"type": "custom-title", "customTitle": "Mine", "sessionId": "s"}).to_string(),
            json!({"type": "ai-title", "aiTitle": "Guess", "sessionId": "s"}).to_string(),
            call("t", "TaskCreate", json!({"subject": "a"})),
            json!({"type": "user", "timestamp": "1970-01-01T00:00:05Z"}).to_string(),
        ];
        let found = session(&lines.join("\n")).unwrap();
        assert_eq!((found.id.as_str(), found.title.as_str()), ("s", "Mine"));
        assert_eq!((found.cwd.as_deref(), found.moved_at_ms), (Some("/w/shop"), 5000));
        assert_eq!(session(&lines[0]), None);
    }

    #[test]
    fn a_transcript_seen_through_two_profiles_is_read_once() {
        let at = |s| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s);
        let list = vec![(at(1), "/a".into()), (at(2), "/b".into()), (at(1), "/a".into())];
        assert_eq!(newest(list), [PathBuf::from("/b"), PathBuf::from("/a")]);
        assert_eq!(newest((0..400).map(|n| (at(n), format!("/{n}").into())).collect()).len(), NEWEST);
    }
}
