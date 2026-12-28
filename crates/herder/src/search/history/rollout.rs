//! History of a Codex home: the thread list names the sessions of a span, their rollout files hold
//! what was said. Codex packs old rollouts with zstd and may leave the old name in its list.
use super::{Budget, ENTRY_TEXT, Entry, History, Meta, TOOL, Window, clip, tool_text};
use crate::adapters::codex::inventory;
use serde_json::Value;
use std::{
    ffi::OsString,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

const UNREADABLE: &str = "history_unreadable";

struct Thread {
    id: String,
    file: PathBuf,
    created_ms: i64,
    updated_ms: i64,
    meta: Meta,
}

/// Pure: the list counts seconds, and some of its rows hold milliseconds.
pub(super) fn milliseconds(stamp: i64) -> i64 {
    if stamp < 100_000_000_000 { stamp.saturating_mul(1000) } else { stamp }
}

/// Pure: what one line of a rollout says inside the span. The rest of the file repeats it as events.
pub(super) fn said(session: &str, line: &str, window: Window) -> Option<Entry> {
    // Most of a rollout is the output of tools; it is not worth parsing.
    if !line.contains("\"response_item\"") {
        return None;
    }
    let row: Value = serde_json::from_str(line).ok()?;
    let at_ms = chrono::DateTime::parse_from_rfc3339(row["timestamp"].as_str()?).ok()?.timestamp_millis();
    if row["type"] != "response_item" || !window.contains(at_ms) {
        return None;
    }
    let payload = &row["payload"];
    let (role, text) = match payload["type"].as_str()? {
        "message" => {
            let role = payload["role"].as_str().filter(|role| matches!(*role, "user" | "assistant"))?;
            let texts: Vec<_> = payload["content"].as_array()?.iter().filter_map(|part| part["text"].as_str()).collect();
            (role, clip(&texts.join("\n"), ENTRY_TEXT).to_owned())
        }
        "function_call" | "custom_tool_call" | "local_shell_call" => {
            let input = ["arguments", "input", "action"].iter().map(|key| &payload[*key]).find(|value| !value.is_null());
            let input = input.map(|value| value.as_str().map_or_else(|| value.to_string(), str::to_owned)).unwrap_or_default();
            (TOOL, tool_text(payload["name"].as_str().unwrap_or("shell"), &input))
        }
        _ => return None,
    };
    (!text.trim().is_empty()).then(|| Entry { session: session.to_owned(), at_ms, role: role.to_owned(), text })
}

pub(super) fn knows(home: &Path, ids: &[String]) -> Result<bool, &'static str> {
    let missing = inventory::unindexed_ids(home, ids).map_err(|_| UNREADABLE)?;
    Ok(missing.len() < ids.len())
}

pub(super) fn read(home: &Path, window: Window, mut budget: Budget) -> Result<History, &'static str> {
    let mut history = History::default();
    let mut threads: Vec<_> = threads(home)?.into_iter().filter(|thread| window.touches(thread.created_ms, thread.updated_ms)).collect();
    threads.sort_by_key(|thread| thread.created_ms);
    for thread in threads {
        if budget.spent() {
            // Files are read one session after another: from here on some hours may be incomplete.
            history.stopped_at_ms = Some(thread.created_ms.max(window.from_ms));
            break;
        }
        match lines(&thread, window, &mut budget) {
            Ok((entries, whole)) => {
                if !whole {
                    history.stopped_at_ms = Some(thread.created_ms.max(window.from_ms));
                }
                if !entries.is_empty() {
                    history.entries.extend(entries);
                    history.sessions.insert(thread.id, thread.meta);
                }
            }
            Err(_) => history.unread += 1,
        }
        if history.stopped_at_ms.is_some() {
            break;
        }
    }
    Ok(history)
}

fn threads(home: &Path) -> Result<Vec<Thread>, &'static str> {
    let db = inventory::open_state(home).map_err(|_| UNREADABLE)?;
    db.prepare("SELECT id,rollout_path,created_at,updated_at,title,cwd FROM threads")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| {
                    Ok(Thread {
                        id: row.get(0)?,
                        file: PathBuf::from(row.get::<_, String>(1)?),
                        created_ms: milliseconds(row.get(2)?),
                        updated_ms: milliseconds(row.get(3)?),
                        meta: Meta { title: row.get(4)?, cwd: row.get(5)? },
                    })
                })?
                .collect()
        })
        .map_err(|_| UNREADABLE)
}

/// What the file says, and whether it was read to its end.
fn lines(thread: &Thread, window: Window, budget: &mut Budget) -> std::io::Result<(Vec<Entry>, bool)> {
    let mut reader = BufReader::with_capacity(256 * 1024, open(&thread.file)?);
    let mut entries = Vec::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        if budget.spent() {
            return Ok((entries, false));
        }
        if let Some(entry) = said(&thread.id, &String::from_utf8_lossy(&line), window) {
            budget.take(std::slice::from_ref(&entry));
            entries.push(entry);
        }
        line.clear();
    }
    Ok((entries, true))
}

pub(crate) fn open(file: &Path) -> std::io::Result<Box<dyn Read>> {
    let packed = |file: &Path| -> std::io::Result<Box<dyn Read>> {
        Ok(Box::new(ruzstd::decoding::StreamingDecoder::new(File::open(file)?).map_err(std::io::Error::other)?))
    };
    if file.extension().is_some_and(|extension| extension == "zst") {
        return packed(file);
    }
    match File::open(file) {
        Ok(plain) => Ok(Box::new(plain)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut name = OsString::from(file);
            name.push(".zst");
            packed(Path::new(&name))
        }
        Err(error) => Err(error),
    }
}
