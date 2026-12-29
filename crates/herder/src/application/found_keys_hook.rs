//! The two tool events of the harness hooks. After a tool, keys in its result
//! become marks. Before a tool, marks become keys again, but only in a command
//! and beside a file path: anywhere else a mark may be a word in a letter,
//! which must not carry the key. Without a place for the keys nothing is hidden.

use super::found_keys::{fill, has_mark, hide, map_strings, mark_text};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(unix)]
use std::fs::{File, OpenOptions};
#[cfg(unix)]
use std::io::{Read, Seek, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::path::PathBuf;

const KEPT_KEYS: usize = 1000;
const LONGEST_KEY: usize = 16 * 1024;
/// Arguments that say a tool runs a command or works on a file.
const PLACES: [&str; 7] = [
    "command",
    "cmd",
    "file_path",
    "path",
    "notebook_path",
    "filePath",
    "patchText",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    name: String,
    value: String,
}

/// The mark of a key: the one it already has, or a new one. The last used key
/// stands at the end, the first ones are forgotten.
pub fn keep(kept: &mut Vec<Kept>, kind: &str, value: &str, id: &str) -> Option<String> {
    if value.len() > LONGEST_KEY {
        return None;
    }
    let known = kept
        .iter()
        .position(|key| key.value == value)
        .map(|at| kept.remove(at));
    let key = known.unwrap_or_else(|| Kept {
        name: format!("found-{kind}-{id}"),
        value: value.to_owned(),
    });
    let mark = mark_text(&key.name);
    kept.push(key);
    let over = kept.len().saturating_sub(KEPT_KEYS);
    kept.drain(..over);
    Some(mark)
}

/// Stands under a result that was replaced whole, where a harness gives the
/// hook only the text.
const REST_LOST: &str = "\n[This call has run. A key was hidden above, so its exit code is not shown.]";

/// The answer to `PostToolUse`. A harness that numbers its turns takes the
/// reason of a block in place of the result, the other reads `updatedToolOutput`.
pub fn after(input: &Value, kept: &mut Vec<Kept>, id: &mut dyn FnMut() -> String) -> Value {
    let shown = &input["tool_response"];
    let result = map_strings(shown, &mut |text| {
        hide(text, &mut |kind, value| keep(kept, kind, value, &id()))
    });
    if result == *shown {
        return json!({});
    }
    if input.get("turn_id").is_some() {
        let text = result
            .as_str()
            .map_or_else(|| result.to_string(), str::to_owned);
        return json!({"decision": "block", "reason": text + REST_LOST});
    }
    json!({"hookSpecificOutput": {"hookEventName": "PostToolUse", "updatedToolOutput": result}})
}

/// The answer to `PreToolUse`.
pub fn before(input: &Value, kept: &[Kept]) -> Value {
    let args = &input["tool_input"];
    if !PLACES.iter().any(|name| args[name].is_string()) {
        return json!({});
    }
    let mut gone = None;
    let filled = map_strings(args, &mut |text| {
        let (text, unknown) = fill(text, &mut |name| {
            kept.iter()
                .find(|key| key.name == name)
                .map(|key| key.value.clone())
        });
        gone = gone.take().or(unknown);
        text
    });
    // A tool of an MCP server may know marks of its own.
    let own = !input["tool_name"]
        .as_str()
        .unwrap_or_default()
        .starts_with("mcp__");
    if let Some(name) = gone.filter(|_| own) {
        let mark = mark_text(&name);
        let reason = format!(
            "{mark} stood for a key in an earlier output and is not known here any more. Read that place again to get a new mark; do not write the mark into a file."
        );
        return json!({"hookSpecificOutput": {
            "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": reason,
        }});
    }
    if filled == *args {
        return json!({});
    }
    let mut output = json!({"hookEventName": "PreToolUse", "updatedInput": filled});
    if input.get("turn_id").is_some() {
        // Here "allow" only means "go on": the approval is asked for apart.
        output["permissionDecision"] = json!("allow");
    }
    json!({"hookSpecificOutput": output})
}

/// The keys live in the memory of the machine, in a file only its user can
/// read, and are gone after a restart of the machine. They are never on a disk.
#[cfg(unix)]
fn file() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    dir.is_dir()
        .then(|| dir.join("agent-herder-found-keys.json"))
}

#[cfg(unix)]
fn open(path: &PathBuf) -> std::io::Result<(File, Vec<Kept>)> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    file.lock()?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok((file, serde_json::from_str(&text).unwrap_or_default()))
}

#[cfg(unix)]
fn save(mut file: File, kept: &[Kept]) -> std::io::Result<()> {
    let text = serde_json::to_vec(kept)?;
    file.set_len(0)?;
    file.rewind()?;
    file.write_all(&text)
}

#[cfg(unix)]
fn random_id() -> String {
    let mut raw = [0_u8; 5];
    let _ = File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut raw));
    raw.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(unix)]
fn answer(input: &Value, path: &PathBuf) -> std::io::Result<Value> {
    if input["hook_event_name"] == "PreToolUse" {
        if !has_mark(&input["tool_input"].to_string()) {
            return Ok(json!({}));
        }
        return Ok(before(input, &open(path)?.1));
    }
    // Most results hold no key and need no file.
    if after(input, &mut Vec::new(), &mut String::new) == json!({}) {
        return Ok(json!({}));
    }
    let (file, mut kept) = open(path)?;
    let answer = after(input, &mut kept, &mut random_id);
    save(file, &kept)?;
    Ok(answer)
}

/// Both events; on any fault the call goes on as if there were no hook.
#[cfg(unix)]
pub fn run(input: &Value) -> Value {
    file()
        .and_then(|path| answer(input, &path).ok())
        .unwrap_or_else(|| json!({}))
}

/// Without a verified ephemeral secret store, do not mint marks or resolve
/// them. The hook protocol reports no intervention, with an explicit diagnostic
/// on a relevant event. No secret material is included in the diagnostic.
#[cfg(not(unix))]
pub fn run(input: &Value) -> Value {
    let needs_store = if input["hook_event_name"] == "PreToolUse" {
        has_mark(&input["tool_input"].to_string())
    } else {
        after(input, &mut Vec::new(), &mut String::new) != json!({})
    };
    if needs_store {
        eprintln!("agent-herder: found-keys hook unavailable on this platform (no verified ephemeral secret store)");
    }
    json!({})
}

#[cfg(test)]
#[path = "found_keys_hook_tests.rs"]
mod tests;
