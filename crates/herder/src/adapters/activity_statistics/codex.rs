//! Sessions of a Codex home: one rollout file each, old ones packed with zstd.
use super::{
    session::{Event, Session, written},
    store::Store,
    summary::{Progress, Seen, Source},
};
use crate::search::history::rollout;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// A rollout read line by line. Pure: the caller owns the file.
#[derive(Default)]
struct Rollout {
    session: Session,
    cwd: String,
    /// Calls that wait for their output: only a call that succeeded counts.
    pending: HashMap<String, Event>,
}

impl Rollout {
    /// A line that is not JSON is skipped: the last one of a live session is often half written.
    fn line(&mut self, line: &str) {
        let Some(at_ms) = stamp(line) else { return };
        self.session.seen_at(at_ms);
        // Most of a rollout repeats itself as events; only these rows are worth parsing.
        if !["\"turn_context\"", "\"token_count\"", "_call"].iter().any(|kind| line.contains(kind)) {
            return;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else { return };
        let payload = &row["payload"];
        match (row["type"].as_str(), payload["type"].as_str()) {
            (Some("turn_context"), _) => {
                if let Some(cwd) = payload["cwd"].as_str() {
                    self.cwd = cwd.to_owned();
                }
                if let Some(model) = payload["model"].as_str().filter(|model| !model.is_empty()) {
                    self.session.model = Some(model.to_owned());
                }
            }
            (Some("event_msg"), Some("token_count")) => {
                let total = payload["info"]["total_token_usage"]["total_tokens"].as_u64();
                self.session.tokens = total.or(self.session.tokens);
            }
            (Some("response_item"), Some("function_call" | "custom_tool_call")) => {
                let Some(id) = payload["call_id"].as_str() else { return };
                let input = &payload[if payload["input"].is_null() { "arguments" } else { "input" }];
                // Function arguments are JSON inside a string; the input of a custom tool is plain text.
                let parsed = input.as_str().and_then(|text| serde_json::from_str::<Value>(text).ok());
                let paths = written(payload["name"].as_str().unwrap_or(""), parsed.as_ref().unwrap_or(input), &self.cwd);
                self.pending.insert(id.to_owned(), Event { at_ms, paths });
            }
            (Some("response_item"), Some("function_call_output" | "custom_tool_call_output")) => {
                let call = payload["call_id"].as_str().and_then(|id| self.pending.remove(id));
                self.session.events.extend(call.filter(|_| succeeded(payload)));
            }
            _ => {}
        }
    }
}

/// Pure: the time of a row without parsing the row, which may hold megabytes of output.
fn stamp(line: &str) -> Option<i64> {
    let (_, rest) = line.split_once("\"timestamp\":")?;
    let text = rest.trim_start().strip_prefix('"')?.split('"').next()?;
    chrono::DateTime::parse_from_rfc3339(text).ok().map(|at| at.timestamp_millis())
}

/// Pure: whether the output of a call tells of success. An output of an unknown shape does.
fn succeeded(payload: &Value) -> bool {
    let failed = |value: &Value| {
        value["is_error"] == true
            || value["isError"] == true
            || !matches!(&value["error"], Value::Null | Value::Bool(false))
            || ["exit_code", "exitCode"].iter().any(|key| value[*key].as_i64().is_some_and(|code| code != 0))
    };
    if failed(payload) {
        return false;
    }
    let Some(text) = payload["output"].as_str() else { return !failed(&payload["output"]) };
    let start = text.trim_start().to_ascii_lowercase();
    let exit = start.split_once("process exited with code ").and_then(|(_, rest)| rest.chars().next());
    !start.starts_with("error:")
        && !start.starts_with("failed:")
        && exit.is_none_or(|digit| !('1'..='9').contains(&digit))
        && !serde_json::from_str::<Value>(text).is_ok_and(|value| failed(&value))
}

struct Rolled {
    path: PathBuf,
    stamp: String,
}

/// The rollouts touched since then by their session name. A session both plain and packed counts once.
fn rollouts(dir: &Path, since_ms: i64, out: &mut BTreeMap<String, Rolled>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            rollouts(&path, since_ms, out)?;
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let packed = name.ends_with(".jsonl.zst");
        let Some(id) = name.strip_suffix(".zst").unwrap_or(&name).strip_suffix(".jsonl") else { continue };
        // The time of the file itself: an archive may be links, made later, to a slow disk.
        // The file may be packed or gone between the listing and here.
        let Ok(meta) = fs::metadata(&path) else { continue };
        let changed = meta.modified()?.duration_since(UNIX_EPOCH).map_or(0, |age| age.as_millis() as i64);
        if changed >= since_ms && !(packed && out.contains_key(id)) {
            out.insert(id.to_owned(), Rolled { path, stamp: format!("{}:{changed}", meta.len()) });
        }
    }
    Ok(())
}

fn parse(path: &Path) -> io::Result<Session> {
    let mut reader = BufReader::with_capacity(256 * 1024, rollout::open(path)?);
    let (mut rolled, mut line) = (Rollout::default(), Vec::new());
    while reader.read_until(b'\n', &mut line)? > 0 {
        rolled.line(&String::from_utf8_lossy(&line));
        line.clear();
    }
    Ok(rolled.session)
}

pub(super) fn read(home: &Path, since_ms: i64, store: &mut Store, progress: &dyn Fn(Progress), each: &mut dyn FnMut(&Session)) -> Seen {
    let mut found = BTreeMap::new();
    if rollouts(&home.join("sessions"), since_ms, &mut found).is_err() {
        return Seen::Unavailable("Каталог сессий Codex недоступен".into());
    }
    // Not every home has an archive.
    let _ = rollouts(&home.join("archived_sessions"), since_ms, &mut found);
    let total = found.len();
    let mut unread = 0;
    for (done, (id, rolled)) in found.iter().enumerate() {
        progress(Progress { harness: Source::Codex, processed: done, total });
        match store.session(Source::Codex, id, &rolled.stamp, || parse(&rolled.path)) {
            Ok(session) => each(&session),
            Err(_) => unread += 1,
        }
    }
    Seen::read(unread, total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn outputs_that_tell_of_failure() {
        for (payload, expected) in [
            (json!({"output": "ok"}), true),
            (json!({"output": [{"type": "input_text", "text": "Error: quoted"}]}), true),
            (json!({"output": "Process exited with code 0\nfine"}), true),
            (json!({"output": "Process exited with code 2\n"}), false),
            (json!({"output": "error: no such file"}), false),
            (json!({"output": "{\"exit_code\":1}"}), false),
            (json!({"output": "ok", "is_error": true}), false),
        ] {
            assert_eq!(succeeded(&payload), expected, "{payload}");
        }
    }

    #[test]
    fn a_half_written_line_changes_nothing_but_the_time() {
        let mut rolled = Rollout::default();
        rolled.line(r#"{"timestamp":"2026-12-28T10:00:00Z","type":"turn_context","payload":{"cwd":"/r","model":"gpt-6"}}"#);
        rolled.line(r#"{"timestamp":"2026-12-28T10:00:05Z","type":"turn_context","payl"#);
        assert_eq!(rolled.session.model.as_deref(), Some("gpt-6"));
        assert_eq!(rolled.session.last_ms.zip(rolled.session.first_ms).map(|(last, first)| last - first), Some(5000));
    }
}
