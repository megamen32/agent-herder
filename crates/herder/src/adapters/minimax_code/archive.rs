//! Persisted messages from a selected MiniMax Code v2 session store.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader},
};
pub fn messages(sessions: &std::path::Path, native_id: &str, limit: usize) -> Result<Value, ()> {
    if native_id.is_empty() || limit == 0 {
        return Err(());
    }
    let mut dirs = vec![(sessions.to_path_buf(), 0)];
    let mut source = None;
    while let Some((dir, depth)) = dirs.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for e in entries {
            let e = e.map_err(|_| ())?;
            if !e.file_type().map_err(|_| ())?.is_dir() {
                continue;
            }
            let path = e.path();
            let name = e.file_name();
            let name = name.to_string_lossy();
            if let Some((_, encoded)) = name.split_once("-session_") {
                let manifest = fs::read(path.join("manifest.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
                let id = manifest
                    .as_ref()
                    .and_then(|m| m["sessionId"].as_str().map(str::to_owned))
                    .or_else(|| {
                        String::from_utf8(URL_SAFE_NO_PAD.decode(encoded).ok()?)
                            .ok()
                            .filter(|s| s.starts_with("mvs_"))
                    });
                if id.as_deref() == Some(native_id) && source.replace(path).is_some() {
                    return Err(());
                }
            } else if depth < 3 && !name.starts_with('.') {
                dirs.push((path, depth + 1));
            }
        }
    }
    let file = fs::File::open(source.ok_or(())?.join("messages.jsonl")).map_err(|_| ())?;
    let mut rows = VecDeque::new();
    for (i, line) in BufReader::new(file).lines().enumerate() {
        let line = line.map_err(|_| ())?;
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let msg = &row["message"];
        let Some(role) = msg["role"].as_str() else {
            continue;
        };
        let text = match &msg["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p.as_str().or_else(|| p["text"].as_str()))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => continue,
        };
        if text.trim().is_empty() {
            continue;
        }
        let id = row["message_id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{native_id}:{i}"));
        rows.push_back(json!({"id":id,"role":role,"text":text,"turn_id":row["turn_id"],"timestamp":msg["timestamp"]}));
        if rows.len() > limit {
            rows.pop_front();
        }
    }
    Ok(json!(rows))
}
