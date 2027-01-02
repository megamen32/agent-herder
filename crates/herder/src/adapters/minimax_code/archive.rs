//! Persisted messages from a selected MiniMax Code v2 session store.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader},
    path::Path,
};

fn archive_id(encoded: &str, manifest: Option<&[u8]>) -> Option<String> {
    manifest
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .and_then(|data| data["sessionId"].as_str().map(str::to_owned))
        .or_else(|| {
            String::from_utf8(URL_SAFE_NO_PAD.decode(encoded).ok()?)
                .ok()
                .filter(|id| id.starts_with("mvs_"))
        })
}

fn archive_message(native_id: &str, index: usize, line: &str) -> Option<Value> {
    let row = serde_json::from_str::<Value>(line).ok()?;
    let msg = &row["message"];
    let role = msg["role"].as_str()?;
    let text = match &msg["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.as_str().or_else(|| p["text"].as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    if text.trim().is_empty() {
        return None;
    }
    let id = row["message_id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{native_id}:{index}"));
    Some(json!({
        "id":id,"role":role,"text":text,"turn_id":row["turn_id"],"timestamp":msg["timestamp"]
    }))
}

fn push_message(rows: &mut VecDeque<Value>, native_id: &str, index: usize, line: &str, limit: usize) {
    if let Some(row) = archive_message(native_id, index, line) {
        rows.push_back(row);
        if rows.len() > limit {
            rows.pop_front();
        }
    }
}

pub fn messages(sessions: &Path, native_id: &str, limit: usize) -> Result<Value, ()> {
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
                let manifest = fs::read(path.join("manifest.json")).ok();
                if archive_id(encoded, manifest.as_deref()).as_deref() == Some(native_id)
                    && source.replace(path).is_some()
                {
                    return Err(());
                }
            } else if depth < 3 && !name.starts_with('.') {
                dirs.push((path, depth + 1));
            }
        }
    }
    let file = fs::File::open(source.ok_or(())?.join("messages.jsonl")).map_err(|_| ())?;
    let mut rows = VecDeque::new();
    for (index, line) in BufReader::new(file).lines().enumerate() {
        let line = line.map_err(|_| ())?;
        push_message(&mut rows, native_id, index, &line, limit);
    }
    Ok(json!(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_identity_precedes_the_encoded_directory_fallback() {
        let fallback = URL_SAFE_NO_PAD.encode("mvs_fallback");
        assert_eq!(archive_id(&fallback, None).as_deref(), Some("mvs_fallback"));
        assert_eq!(
            archive_id(&fallback, Some(br#"{"sessionId":"mvs_exact"}"#)).as_deref(),
            Some("mvs_exact")
        );
        assert_eq!(archive_id(&URL_SAFE_NO_PAD.encode("other"), None), None);
    }

    #[test]
    fn message_projection_preserves_the_native_id_and_visible_parts() {
        let line = r#"{"message_id":"n","message":{"role":"user","content":["one",{"text":"two"}]}}"#;
        let message = archive_message("s", 2, line).unwrap();
        assert_eq!(message["id"], "n");
        assert_eq!(message["text"], "one\ntwo");
        assert!(archive_message("s", 0, "invalid").is_none());
    }

    #[test]
    fn tail_skips_nonmessages_and_keeps_stable_original_indices() {
        let lines = [
            r#"{"message":{"role":"user","content":"first"}}"#,
            "invalid",
            r#"{"message":{"role":"assistant","content":"last"}}"#,
        ];
        let mut tail = VecDeque::new();
        for (index, line) in lines.into_iter().enumerate() {
            push_message(&mut tail, "s", index, line, 1);
        }
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0]["id"], "s:2");
    }
}
