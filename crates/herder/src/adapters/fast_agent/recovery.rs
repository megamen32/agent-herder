//! Read only the live journal allocated to this exact CLI invocation.
use super::{load, native_id};
use serde_json::Value;
use std::{
    borrow::Cow,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

const PREFIX: &str = "fast-agent-live-";
const RANDOM_LEN: usize = 6;
pub(super) const OUTPUT: &str = "turn.atif.jsonl";
const EVENTS: &str = "turn.atif-e.jsonl";

pub(super) fn resume_error(row: &Value) -> Option<&'static str> {
    row["process"]
        .is_null()
        .then_some("FastAgent process identity unavailable; cannot safely resume")
}

pub(super) fn begin(dir: &Path) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(PREFIX)
        .rand_bytes(RANDOM_LEN)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(dir)
}

pub(super) fn capture_path(dir: &Path, row: &Value) -> Option<PathBuf> {
    let name = row["fastAgentCapture"].as_str()?;
    let suffix = name.strip_prefix(PREFIX)?;
    if suffix.len() != RANDOM_LEN || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(dir.join(name))
}

fn first_native_event(lines: &[u8]) -> Option<String> {
    lines.split(|b| *b == b'\n').take(2).find_map(|line| {
        let event: Value = serde_json::from_slice(line).ok()?;
        if event["type"] != "event"
            || event
                .pointer("/event/session/extensions/ai.fast-agent/producer/name")
                .and_then(Value::as_str)
                != Some("fast-agent")
        {
            return None;
        }
        let id = native_id(&event, None)?;
        (!id.starts_with("run_")).then_some(id)
    })
}

pub(super) fn checkpoint(capture: &Path, home: &Path) -> Option<String> {
    // The session event is first (after the format header if present). The
    // rest may contain prompts, tool data and a partially written last event.
    let mut prefix = Vec::new();
    let mut input = BufReader::new(File::open(capture.join(EVENTS)).ok()?.take(8192));
    input.read_until(b'\n', &mut prefix).ok()?;
    input.read_until(b'\n', &mut prefix).ok()?;
    let id = first_native_event(&prefix)?;
    snapshot(home, &id).map(|_| id)
}

/// Call only with an ID already validated by `native_id`.
pub(super) fn snapshot(home: &Path, id: &str) -> Option<Value> {
    let snapshot = load(&home.join("sessions").join(id).join("session.json")).ok()?;
    (snapshot["session_id"] == id).then_some(snapshot)
}

pub(super) fn discard(path: Option<&Path>) {
    if let Some(path) = path {
        let _ = fs::remove_dir_all(path);
    }
}

pub(super) fn continuation<'a>(resumed: bool, native: bool, text: &'a str) -> Cow<'a, str> {
    const CUT: &str = "Your turn was cut off by a Herder restart.";
    match (resumed, native) {
        (false, _) => Cow::Borrowed(text),
        (true, true) => Cow::Borrowed(concat!(
            "Your turn was cut off by a Herder restart. ",
            "Continue where you left off."
        )),
        (true, false) => Cow::Owned(format!(
            "{CUT} Continue in the same workspace. Find this item's existing worktree and inspect its branch, \
             changes, commits and any PR first; preserve the work and do not repeat actions that already \
             happened.\n\nOriginal task:\n{text}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recovery_needs_process_identity_but_not_a_native_session_id() {
        assert!(resume_error(&json!({"nativeId":"has-a-session"})).is_some());
        assert_eq!(resume_error(&json!({"process":{"pid":12}})), None);
    }

    #[test]
    fn only_a_native_session_event_supplies_a_candidate() {
        let frame = |id: &str| {
            json!({"type":"event","session_id":id,
                "event":{"session":{"extensions":{"ai.fast-agent":{"producer":{"name":"fast-agent"}}}}}})
        };
        let valid = format!(
            "{{\"type\":\"meta\"}}\n{}\n{{invalid tail",
            frame("native-id")
        );
        assert_eq!(
            first_native_event(valid.as_bytes()).as_deref(),
            Some("native-id")
        );
        for bad in [
            frame("../other"),
            frame("run_synthetic"),
            json!({"session_id":"other"}),
        ] {
            assert_eq!(first_native_event(bad.to_string().as_bytes()), None);
        }
    }

    #[test]
    fn capture_path_must_be_inside_this_worker_directory() {
        let dir = Path::new("/worker");
        for bad in ["../other", "fast-agent-live-../abc", "fast-agent-live-abc"] {
            assert!(capture_path(dir, &json!({"fastAgentCapture":bad})).is_none());
        }
        assert_eq!(
            capture_path(dir, &json!({"fastAgentCapture":"fast-agent-live-aBc123"})),
            Some(dir.join("fast-agent-live-aBc123"))
        );
    }

    #[test]
    fn only_worktree_recovery_needs_the_original_brief() {
        for (resumed, native, expected) in [
            (false, false, "brief"),
            (false, true, "brief"),
            (true, true, "Continue where you left off."),
            (true, false, "Original task:\nbrief"),
        ] {
            assert!(continuation(resumed, native, "brief").ends_with(expected));
        }
    }
}
