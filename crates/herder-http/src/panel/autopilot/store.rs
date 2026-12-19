//! The edge of the autopilot files: where they live, and how they are read and
//! atomically replaced. Parsing and decisions are in the sibling pure modules.
use super::policy::{Loaded, parse_document};
use serde_json::Value;
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// The autopilot state directory: the same one the Rust judge and the operator read.
pub(super) fn state_dir() -> PathBuf {
    env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".local/state/agent-herder/autopilot-live")
        })
}

pub(super) fn policy_path() -> PathBuf {
    env::var("AGENT_HERDER_AUTOPILOT_POLICY_STORE")
        .ok()
        .map(|path| path.trim().to_owned())
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| state_dir().join("autopilot-policy.json"))
}

pub(super) fn sessions_path() -> PathBuf {
    state_dir().join("sessions.json")
}

pub(super) fn choices_path() -> PathBuf {
    state_dir().join("choices.json")
}

/// `Ok(None)` when the file does not exist; an unreadable or malformed file is an error.
fn read(path: &Path) -> Result<Option<Value>, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|error| error.to_string()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn load_policy(path: &Path) -> Loaded {
    match read(path) {
        Ok(None) => Loaded::Absent,
        Ok(Some(document)) => parse_document(&document).map_or_else(Loaded::Invalid, Loaded::Valid),
        Err(message) => Loaded::Invalid(message),
    }
}

/// A JSON state file that is absent (use `empty`) or passes `valid`. Anything else is an
/// error, so a corrupt file is never silently overwritten.
pub(super) fn load(path: &Path, empty: Value, valid: fn(&Value) -> bool) -> Result<Value, ()> {
    match read(path) {
        Ok(None) => Ok(empty),
        Ok(Some(value)) if valid(&value) => Ok(value),
        _ => Err(()),
    }
}

/// Replace the file atomically: write a private temporary file next to it, then rename.
pub(super) fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("state path has no directory"))?;
    fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("state.json");
    let temporary = dir.join(format!(".{name}.{}.tmp", Uuid::new_v4()));
    let mut body = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    body.push('\n');
    let result = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(body.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn write_then_load_round_trips_through_a_unique_directory() {
        let dir = std::env::temp_dir().join(format!("autopilot-store-{}", Uuid::new_v4()));
        let path = dir.join("sessions.json");
        let empty = json!({"version": 1, "sessions": []});
        assert_eq!(load(&path, empty.clone(), |_| true), Ok(empty.clone()));
        let value = json!({"version": 1, "sessions": [{"harness": "claude"}]});
        write_json(&path, &value).unwrap();
        assert_eq!(load(&path, empty.clone(), |_| true), Ok(value));
        assert_eq!(load(&path, empty, |_| false), Err(()), "an invalid file is refused, not replaced");
        fs::remove_dir_all(&dir).unwrap();
    }
}
