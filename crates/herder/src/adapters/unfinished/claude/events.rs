//! A hook only leaves a coalesced hint. It never waits for the reader, reads
//! transcript content, or changes the hook's answer to Claude.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

pub(super) fn profile(name: &str) -> bool {
    name == ".claude" || name.starts_with(".claude-")
}

fn transcript(input: &Value) -> Option<&Path> {
    match input["hook_event_name"].as_str()? {
        "Stop" => {}
        "PostToolUse"
            if matches!(
                input["tool_name"].as_str(),
                Some("TodoWrite" | "TaskCreate" | "TaskUpdate")
            ) => {}
        _ => return None,
    }
    let id = input["session_id"].as_str()?;
    let path = Path::new(input["transcript_path"].as_str()?);
    (path.is_absolute() && path.extension()? == "jsonl" && path.file_stem()?.to_str()? == id)
        .then_some(path)
}

/// Only top-level transcripts under the same profiles as the reconciler.
/// Recheck after resolving links; a hook cannot ask the reader to open an
/// arbitrary file outside the selected projects directory.
fn allowed(home: &Path, path: &Path) -> Option<PathBuf> {
    let mut parts = path.strip_prefix(home).ok()?.components();
    let Component::Normal(name) = parts.next()? else {
        return None;
    };
    if !profile(name.to_str()?)
        || parts.next()? != Component::Normal(std::ffi::OsStr::new("projects"))
    {
        return None;
    }
    let Component::Normal(_) = parts.next()? else {
        return None;
    };
    let Component::Normal(_) = parts.next()? else {
        return None;
    };
    if parts.next().is_some() || path.extension()? != "jsonl" {
        return None;
    }
    let root = home.join(name).join("projects").canonicalize().ok()?;
    let real = path.canonicalize().ok()?;
    let relative = real.strip_prefix(root).ok()?;
    (relative.components().count() == 2 && real.file_name() == path.file_name()).then_some(real)
}

fn inbox(home: &Path) -> PathBuf {
    home.join(".cache/agent-herder/claude-unfinished-events")
}

pub fn record_hook(home: &Path, input: &Value) {
    if let Some(path) = transcript(input)
        && allowed(home, path).is_some()
        && let Err(error) = record(home, path)
    {
        eprintln!("claude unfinished hook: could not record event: {error}");
    }
}

fn record(home: &Path, path: &Path) -> io::Result<()> {
    let dir = inbox(home);
    fs::create_dir_all(&dir)?;
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
    temp.write_all(bytes)?;
    let key: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    temp.persist(dir.join(key).with_extension("event"))
        .map_err(|e| e.error)?;
    Ok(())
}

pub(super) fn drain(home: &Path, now: SystemTime) -> io::Result<Vec<PathBuf>> {
    let dir = inbox(home);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "event") || !entry.file_type()?.is_file() {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        // Also look at fresh hints, but do not consume them yet: a tool's
        // result may not have reached the JSONL. Recheck on the next read.
        if now.duration_since(metadata.modified()?).unwrap_or_default() < Duration::from_secs(2) {
            if let Some(real) = read_hint(home, &path)? {
                paths.push(real);
            }
            continue;
        }
        // Take the hint atomically. A hook writing during the read leaves a new
        // hint at the original name. If the process dies, its next read baselines.
        let claimed = tempfile::NamedTempFile::new_in(&dir)?;
        match fs::rename(&path, claimed.path()) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
        if let Some(real) = read_hint(home, claimed.path())? {
            paths.push(real);
        }
    }
    Ok(paths)
}

fn read_hint(home: &Path, path: &Path) -> io::Result<Option<PathBuf>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes)?;
    Ok(String::from_utf8(bytes)
        .ok()
        .filter(|s| s.len() <= 8192)
        .and_then(|path| allowed(home, Path::new(&path))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_stop_and_todo_tools_with_a_matching_transcript_are_hints() {
        let mut input =
            json!({"hook_event_name":"Stop","session_id":"abc","transcript_path":"/tmp/abc.jsonl"});
        assert_eq!(transcript(&input), Some(Path::new("/tmp/abc.jsonl")));
        input["hook_event_name"] = json!("PostToolUse");
        input["tool_name"] = json!("TaskUpdate");
        assert!(transcript(&input).is_some());
        input["tool_name"] = json!("Bash");
        assert!(transcript(&input).is_none());
        input["hook_event_name"] = json!("Stop");
        input["session_id"] = json!("other");
        assert!(transcript(&input).is_none());
        assert!(profile(".claude") && profile(".claude-work") && !profile(".claudex"));
    }
}
