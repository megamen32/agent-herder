//! FastAgent's ATIF v2 event journal emits its native session ID before
//! the one-shot prompt runs. The final trajectory alone cannot survive a kill.
use super::{load, native_id};
use crate::adapters::claude::worker::atomic;
use serde_json::{json, Value};
use std::{
    env,
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

const PREFIX: &str = "fast-agent-capture-";
const KEY: &str = "fastAgentCapture";
pub(super) const ATIF: &str = "turn.atif.jsonl";
const EVENTS: &str = "turn.atif-e.jsonl";

/// Private, unique to this generation. Bind it under the worker's existing
/// turn lock before spawn so the next runner can find it even after SIGKILL.
pub(super) fn begin(dir: &Path, row: &mut Value) -> io::Result<TempDir> {
    let old = capture_name(row).map(|name| dir.join(name));
    let capture = tempfile::Builder::new()
        .prefix(PREFIX)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(dir)?;
    let name = capture
        .path()
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(io::ErrorKind::InvalidData)?;
    row[KEY] = json!({"turn":row["turn"],"directory":name});
    // An old generation's dead PID is not evidence that the next one is dead.
    row["process"] = Value::Null;
    atomic(&dir.join("session"), row)?;
    if let Some(old) = old {
        // Recovery already stored the verified ID in the row before relaunch.
        // This is only scratch space for a reaped generation, never a native session.
        let _ = fs::remove_dir_all(old);
    }
    Ok(capture)
}

fn capture_name(row: &Value) -> Option<&str> {
    let capture = &row[KEY];
    if !row["turn"].is_string() || capture["turn"] != row["turn"] {
        return None;
    }
    let name = capture["directory"].as_str()?;
    let suffix = name.strip_prefix(PREFIX)?;
    (!suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(name)
}

/// A complete startup event in our capture identifies the exact session. Do
/// not infer it from newest-by-time, by worktree, or from the model's output.
fn started_session(log: &[u8], previous: Option<&str>) -> Option<String> {
    let mut records = log.split_inclusive(|&byte| byte == b'\n');
    let meta: Value = serde_json::from_slice(records.next()?.strip_suffix(b"\n")?).ok()?;
    if meta["type"] != "meta"
        || meta["meta"]["document_type"] != "events"
        || !meta["meta"]["schema_version"]
            .as_str()?
            .starts_with("ATIF-v2.")
    {
        return None;
    }
    let event: Value = serde_json::from_slice(records.next()?.strip_suffix(b"\n")?).ok()?;
    if event["type"] != "event"
        || event.get("trajectory_id").is_some()
        || event
            .pointer("/event/session/extensions/ai.fast-agent/producer/name")?
            .as_str()
            != Some("fast-agent")
    {
        return None;
    }
    native_id(&event, previous)
}

fn read_start(dir: &Path, row: &Value, previous: Option<&str>) -> Option<String> {
    let event_path = dir.join(capture_name(row)?).join(EVENTS);
    // Never read the rest of the trajectory (including prompts or tool data).
    let mut start = Vec::new();
    File::open(event_path)
        .ok()?
        .take(16_384)
        .read_to_end(&mut start)
        .ok()?;
    started_session(&start, previous)
}

pub(super) fn verified_session(home: &Path, id: &str) -> Option<Value> {
    let session = load(&home.join("sessions").join(id).join("session.json")).ok()?;
    (session["session_id"] == id).then_some(session)
}

/// The shared runner calls this under the lock after observing the old CLI.
/// It saves the selected ID before launching the continuation.
pub(super) fn prepare_resume(dir: &Path, row: &mut Value) -> Option<&'static str> {
    if row["process"].is_null() {
        return Some("FastAgent process identity unavailable; cannot safely resume");
    }
    let Some(home) = env::var_os("FAST_AGENT_HOME").map(PathBuf::from) else {
        return Some("FastAgent home unavailable; cannot safely resume");
    };
    let previous = native_id(&json!({"session_id":row["nativeId"]}), None);
    let id = read_start(dir, row, previous.as_deref()).or(previous);
    if let Some(id) = id.filter(|id| verified_session(&home, id).is_some()) {
        row["nativeId"] = json!(id);
        None
    } else {
        Some(crate::error::FAST_AGENT_INTERRUPTED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_capture_from_this_turn_with_a_safe_name_is_read() {
        for (turn, name, accepted) in [
            ("this", "fast-agent-capture-abc21", true),
            ("old", "fast-agent-capture-abc21", false),
            ("this", "fast-agent-capture-../elsewhere", false),
            ("this", "fast-agent-capture-", false),
        ] {
            let row = json!({"turn":"this",(KEY):{"turn":turn,"directory":name}});
            assert_eq!(capture_name(&row), accepted.then_some(name));
        }
    }

    #[test]
    fn native_id_comes_only_from_a_complete_fast_agent_start_event() {
        let header =
            r#"{"type":"meta","meta":{"schema_version":"ATIF-v2.0","document_type":"events"}}"#;
        let event = r#"{"type":"event","session_id":"native-one","event":{"session":{"extensions":{"ai.fast-agent":{"producer":{"name":"fast-agent"}}}}}}"#;
        let cases = [
            (
                format!("{header}\n{event}\nmalformed later record"),
                None,
                Some("native-one"),
            ),
            (
                format!("{header}\n{event}\n"),
                Some("native-one"),
                Some("native-one"),
            ),
            (format!("{header}\n{event}\n"), Some("native-two"), None),
            (format!("{header}\n{event}"), None, None),
            (
                format!("{header}\n{event}\n")
                    .replace(r#""name":"fast-agent""#, r#""name":"other""#),
                None,
                None,
            ),
            (
                format!("{header}\n{event}\n").replace("native-one", "latest"),
                None,
                None,
            ),
            (
                format!("{header}\n{event}\n").replace("events", "trajectories"),
                None,
                None,
            ),
        ];
        for (log, previous, expected) in cases {
            assert_eq!(
                started_session(log.as_bytes(), previous).as_deref(),
                expected,
                "{log}"
            );
        }
    }
}
