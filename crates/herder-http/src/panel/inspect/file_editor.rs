//! Exact, on-demand file attribution. The transcript is evidence of a write
//! only when its successful receipt and whole-file payload are bound to this
//! checkout and the present bytes still match. No inference from mentions.
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_PATH: usize = 4096;

#[derive(Debug, PartialEq)]
struct Commit {
    id: String,
    author: String,
    authored_at: String,
    committed_at: String,
}

#[derive(Debug, PartialEq)]
struct RecordedEdit {
    at: String,
    bytes: Vec<u8>,
}

/// A literal path within the exact session directory. The caller must still
/// open it without following a symlink.
fn relative(cwd: &str, raw: &str) -> Option<PathBuf> {
    if !Path::new(cwd).is_absolute() || raw.is_empty() || raw.len() > MAX_PATH || raw.contains('\0')
    {
        return None;
    }
    let raw = Path::new(raw);
    let rel = if raw.is_absolute() {
        raw.strip_prefix(cwd).ok()?
    } else {
        raw
    };
    let mut result = PathBuf::new();
    for component in rel.components() {
        match component {
            Component::CurDir => (),
            Component::Normal(name) if name != ".git" => result.push(name),
            _ => return None,
        }
    }
    (!result.as_os_str().is_empty()).then_some(result)
}

fn commit(raw: &str) -> Option<Commit> {
    let parts: Vec<_> = raw.trim_end_matches('\n').split('\0').collect();
    let [id, author, authored, committed] = parts.as_slice() else {
        return None;
    };
    if !matches!(id.len(), 40 | 64)
        || !id.bytes().all(|c| c.is_ascii_hexdigit())
        || author.trim().is_empty()
        || author.len() > 512
        || author.chars().any(char::is_control)
        || stamp(authored).is_none()
        || stamp(committed).is_none()
    {
        return None;
    }
    Some(Commit {
        id: (*id).into(),
        author: (*author).into(),
        authored_at: (*authored).into(),
        committed_at: (*committed).into(),
    })
}

fn stamp(raw: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.timestamp_millis())
}

/// Paths in receipts are absolute, or explicitly tied to this checkout by
/// the actual call's working directory. Today's session cwd alone is not
/// proof of where an old relative write happened.
fn bound_path(cwd: &str, raw: &str, call_cwd: Option<&str>, wanted: &Path) -> bool {
    (Path::new(raw).is_absolute() || call_cwd == Some(cwd))
        && relative(cwd, raw).as_deref() == Some(wanted)
}

fn add_patch(raw: &str) -> Option<(&str, Vec<u8>)> {
    if raw.len() > MAX_FILE_BYTES * 2 {
        return None;
    }
    let mut lines = raw.lines();
    if lines.next()? != "*** Begin Patch" {
        return None;
    }
    let path = lines.next()?.strip_prefix("*** Add File: ")?;
    let mut bytes = Vec::new();
    loop {
        let line = lines.next()?;
        if line == "*** End Patch" {
            return (lines.next().is_none() && bytes.len() <= MAX_FILE_BYTES)
                .then_some((path, bytes));
        }
        let line = line.strip_prefix('+')?;
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        if bytes.len() > MAX_FILE_BYTES {
            return None;
        }
    }
}

fn call_id(part: &Value) -> Option<&str> {
    part["call_id"]
        .as_str()
        .or(part["toolCallId"].as_str())
        .or(part["tool_use_id"].as_str())
        .filter(|id| !id.is_empty())
}

fn whole_write(call: &Value, result: &Value, cwd: &str, wanted: &Path) -> Option<Vec<u8>> {
    let name = call["name"].as_str()?;
    if result["name"] != name || result["error"] == true {
        return None;
    }
    let input = &call["input"];
    let parsed = input
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok());
    let input = parsed.as_ref().unwrap_or(input);
    let call_cwd = call["cwd"]
        .as_str()
        .or(input["cwd"].as_str())
        .or(input["workdir"].as_str());
    let output = result["output"].as_str()?;
    if matches!(name, "apply_patch" | "functions.apply_patch") {
        let patch = input
            .as_str()
            .or(input["patch"].as_str())
            .or(input["patchText"].as_str())?;
        let (path, bytes) = add_patch(patch)?;
        let mut lines = output.lines();
        if lines.next()? != "Success. Updated the following files:" {
            return None;
        }
        let reported = lines.next()?.strip_prefix("A ")?;
        if lines.next().is_some()
            || !bound_path(cwd, path, call_cwd, wanted)
            || !bound_path(cwd, reported, call_cwd, wanted)
        {
            return None;
        }
        Some(bytes)
    } else if matches!(name, "Write" | "write_file") && result["error"] == false {
        let path = input["file_path"].as_str().or(input["path"].as_str())?;
        let content = input["content"].as_str().or(input["file_text"].as_str())?;
        let reported = output
            .trim_end()
            .strip_prefix("File created successfully at: ")
            .or_else(|| {
                output
                    .trim_end()
                    .strip_prefix("File updated successfully at: ")
            })?;
        if content.len() > MAX_FILE_BYTES
            || !bound_path(cwd, path, call_cwd, wanted)
            || !bound_path(cwd, reported, call_cwd, wanted)
        {
            return None;
        }
        Some(content.as_bytes().to_vec())
    } else {
        None
    }
}

/// A later explicit write attempt to this path can invalidate older proof;
/// do not walk past it merely because its result is missing or unsupported.
fn write_mentions(call: &Value, cwd: &str, wanted: &Path) -> bool {
    let name = call["name"].as_str().unwrap_or("");
    let input = &call["input"];
    let parsed = input
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok());
    let input = parsed.as_ref().unwrap_or(input);
    let same = |raw: &str| relative(cwd, raw).as_deref() == Some(wanted);
    if matches!(
        name,
        "Write" | "write_file" | "Edit" | "edit_file" | "write" | "edit"
    ) && input["file_path"]
        .as_str()
        .or(input["path"].as_str())
        .is_some_and(same)
    {
        return true;
    }
    matches!(name, "apply_patch" | "functions.apply_patch")
        && input
            .as_str()
            .or(input["patch"].as_str())
            .or(input["patchText"].as_str())
            .is_some_and(|patch| {
                patch.lines().any(|line| {
                    ["*** Add File: ", "*** Update File: ", "*** Delete File: "]
                        .iter()
                        .find_map(|prefix| line.strip_prefix(prefix))
                        .is_some_and(same)
                })
            })
}

/// Native projection must preserve the matching call ID and actual completion
/// time. Old or incomplete projections cannot prove an edit; no name/time
/// heuristics are used for that case.
fn recorded_edit(
    messages: &[Value],
    complete: bool,
    cwd: &str,
    path: &Path,
) -> Option<RecordedEdit> {
    if !complete {
        return None;
    }
    for message in messages.iter().rev() {
        if message["role"] != "assistant" {
            continue;
        }
        let Some(parts) = message["parts"].as_array() else {
            continue;
        };
        let calls: Vec<_> = parts
            .iter()
            .filter(|part| part["type"] == "tool_call")
            .collect();
        if !calls.iter().any(|call| write_mentions(call, cwd, path)) {
            continue;
        }
        let results: Vec<_> = parts
            .iter()
            .filter(|part| part["type"] == "tool_result")
            .collect();
        let ([call], [result]) = (calls.as_slice(), results.as_slice()) else {
            return None;
        };
        let at = result["timestamp"].as_str()?;
        stamp(at)?;
        let linked = matches!((call_id(call), call_id(result)), (Some(a), Some(b)) if a == b);
        return linked
            .then(|| whole_write(call, result, cwd, path))
            .flatten()
            .map(|bytes| RecordedEdit {
                at: at.into(),
                bytes,
            });
    }
    None
}

fn answer(
    path: &str,
    dirty: Option<bool>,
    committed: Option<Commit>,
    edit: Option<RecordedEdit>,
    actual: Option<Vec<u8>>,
    session_id: &str,
    reason: &str,
) -> Value {
    let evidence = committed
        .as_ref()
        .map(|c| {
            json!({"id":c.id,"author":c.author,"authoredAt":c.authored_at,
        "committedAt":c.committed_at})
        })
        .unwrap_or(Value::Null);
    let editor = match (dirty, committed.as_ref(), edit, actual) {
        (Some(false), Some(c), _, _) => {
            json!({"kind":"commit","author":c.author,"commit":c.id,"at":c.authored_at})
        }
        (Some(true), last, Some(edit), Some(bytes))
            if !session_id.is_empty()
                && edit.bytes == bytes
                && last.is_none_or(|c| {
                    stamp(&edit.at)
                        .zip(stamp(&c.committed_at))
                        .is_some_and(|(edit, commit)| edit > commit)
                }) =>
        {
            json!({"kind":"session","sessionId":session_id,"at":edit.at,"proof":"recorded_edit_matches_current_bytes"})
        }
        _ => json!({"kind":"unknown","reason":reason}),
    };
    json!({"path":path,"dirty":dirty,"committed":evidence,"lastEditor":editor})
}

fn open_regular(cwd: &str, path: &Path) -> Option<std::fs::File> {
    use rustix::fs::{Mode, OFlags, open, openat};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut dir = open(cwd, flags, Mode::empty()).ok()?;
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_some() {
            dir = openat(
                &dir,
                part.as_os_str(),
                flags | OFlags::NOFOLLOW,
                Mode::empty(),
            )
            .ok()?;
        } else {
            let fd = openat(
                &dir,
                part.as_os_str(),
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .ok()?;
            let file = std::fs::File::from(fd);
            return file.metadata().ok()?.is_file().then_some(file);
        }
    }
    None
}

async fn exact_git(cwd: &str, args: &[&str]) -> Option<String> {
    let mut command = tokio::process::Command::new("git");
    let output = tokio::time::timeout(
        Duration::from_secs(2),
        command
            .kill_on_drop(true)
            .arg("--no-optional-locks")
            .arg("--literal-pathspecs")
            .args(["-c", "core.fsmonitor=false", "-C", cwd])
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() || output.stdout.len() > 8192 {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn dirty_status(raw: &str) -> Option<bool> {
    if raw.is_empty() {
        return Some(false);
    }
    // One literal, existing regular file, no rename pairs or directory scans.
    let entries = raw.split('\0').collect::<Vec<_>>();
    let [entry, ""] = entries.as_slice() else {
        return None;
    };
    (entry.len() > 3 && entry.as_bytes()[2] == b' ').then_some(true)
}

pub(super) async fn inspect(
    session: &Value,
    messages: &[Value],
    complete: bool,
    local_host: &str,
    raw: &str,
) -> Value {
    let unknown = |reason| answer(raw, None, None, None, None, "", reason);
    if session["hostId"].as_str() != Some(local_host) {
        return unknown("nonlocal_checkout");
    }
    let Some(cwd) = session["cwd"].as_str() else {
        return unknown("checkout_unknown");
    };
    let Some(path) = relative(cwd, raw) else {
        return unknown("invalid_path");
    };
    let Some(relative) = path.to_str() else {
        return unknown("invalid_path");
    };
    let edit = recorded_edit(messages, complete, cwd, &path);
    let safe_path = {
        let cwd = cwd.to_owned();
        let path = path.clone();
        let task = tokio::task::spawn_blocking(move || open_regular(&cwd, &path).is_some());
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false)
    };
    if !safe_path {
        return unknown("file_unavailable");
    }
    let status_args = [
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--untracked-files=all",
        "--",
        relative,
    ];
    let log_args = [
        "log",
        "-1",
        "--follow",
        "--no-show-signature",
        "--format=%H%x00%an%x00%aI%x00%cI",
        "--",
        relative,
    ];
    let (status, log) = tokio::join!(exact_git(cwd, &status_args), exact_git(cwd, &log_args));
    let dirty = status.as_deref().and_then(dirty_status);
    let committed = log.as_deref().and_then(commit);
    let file = {
        let cwd = cwd.to_owned();
        let path = path.clone();
        let read = dirty == Some(true) && edit.is_some();
        let task = tokio::task::spawn_blocking(move || {
            let file = open_regular(&cwd, &path)?;
            let bytes = if read && file.metadata().ok()?.len() <= MAX_FILE_BYTES as u64 {
                let mut bytes = Vec::new();
                file.take(MAX_FILE_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
                    .ok()?;
                (bytes.len() <= MAX_FILE_BYTES).then_some(bytes)
            } else {
                None
            };
            Some(bytes)
        });
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    };
    let Some(bytes) = file else {
        return unknown("file_unavailable");
    };
    answer(
        relative,
        dirty,
        committed,
        edit,
        bytes,
        session["id"].as_str().unwrap_or(""),
        if dirty == Some(true) {
            "local_editor_unknown"
        } else {
            "git_evidence_unavailable"
        },
    )
}

#[cfg(test)]
#[path = "file_editor/tests.rs"]
mod tests;
