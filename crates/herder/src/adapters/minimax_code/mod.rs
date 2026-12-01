//! Persisted messages from a selected MiniMax Code v2 session store.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use herder::{
    application::scoped_stop::mcp_read::ScopedMessageReader,
    domain::address::{InstanceRef, SessionAddress},
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader},
    path::PathBuf,
};
pub struct StoredMessages {
    pub instance: InstanceRef,
    pub sessions: PathBuf,
}
impl ScopedMessageReader for StoredMessages {
    fn read_messages(&mut self, a: &SessionAddress) -> Result<Value, ()> {
        if self.instance != a.instance || a.native_session_id.is_empty() {
            return Err(());
        }
        let mut dirs = vec![(self.sessions.clone(), 0)];
        let mut source = None;
        let mut partial = false;
        while let Some((dir, depth)) = dirs.pop() {
            let Ok(entries) = fs::read_dir(dir) else {
                partial = true;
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
                    if id.as_deref() == Some(a.native_session_id.as_str())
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
        for (i, line) in BufReader::new(file).lines().enumerate() {
            let line = line.map_err(|_| ())?;
            let Ok(row) = serde_json::from_str::<Value>(&line) else {
                partial = true;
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
                .unwrap_or_else(|| format!("{}:{i}", a.native_session_id));
            rows.push_back(json!({"id":id,"role":role,"text":text,"turn_id":row["turn_id"],"timestamp":msg["timestamp"]}));
            if rows.len() > 200 {
                rows.pop_front();
                partial = true;
            }
        }
        Ok(
            json!({"messages":rows,"next_cursor":null,"backwards_cursor":null,"partial":partial,"source":"native-store"}),
        )
    }
}
