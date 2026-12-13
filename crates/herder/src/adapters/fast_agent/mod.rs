//! Read a Fast Agent session from its explicitly selected native home.
use herder::{
    application::scoped_stop::mcp_read::ScopedMessageReader,
    domain::address::{InstanceRef, SessionAddress},
};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};
fn project_history(id: &str, history: &Value) -> Result<Vec<Value>, ()> {
    Ok(history["messages"].as_array().ok_or(())?.iter().enumerate().map(|(index, msg)| {
        let role = msg["role"].as_str().unwrap_or("system");
        let text = match &msg["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts.iter().filter_map(|p| p.as_str().or_else(|| p["text"].as_str())).collect::<Vec<_>>().join("\n"),
            _ => String::new(),
        };
        json!({"id":format!("{id}:{index}"),"role":role,"text":text,"timestamp":msg["timestamp"]})
    }).collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_projection_handles_content_and_missing_messages() {
        let history = json!({"messages":[{"role":"user","content":[{"text":"one"},"two"]},{"content":"done"}]});
        assert_eq!(json!(project_history("s", &history).unwrap()), json!([
            {"id":"s:0","role":"user","text":"one\ntwo","timestamp":null},
            {"id":"s:1","role":"system","text":"done","timestamp":null}
        ]));
        assert!(project_history("s", &json!({})).is_err());
    }
}

pub struct FastAgentReader {
    pub instance: InstanceRef,
    pub home: PathBuf,
}

impl ScopedMessageReader for FastAgentReader {
    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
        if self.instance != address.instance || address.native_session_id.is_empty() {
            return Err(());
        }
        let id = address
            .native_session_id
            .strip_prefix("fast-agent:")
            .unwrap_or(&address.native_session_id);
        let mut dirs = vec![self.home.join("sessions")];
        let mut selected = None;
        let mut partial = false;
        while let Some(parent) = dirs.pop() {
            let entries = fs::read_dir(&parent).map_err(|_| ())?;
            for entry in entries {
                let entry = entry.map_err(|_| ())?;
                if !entry.file_type().map_err(|_| ())?.is_dir() {
                    continue;
                }
                let dir = entry.path();
                match fs::read(dir.join("session.json")) {
                    Ok(bytes) => {
                        let Ok(meta) = serde_json::from_slice::<Value>(&bytes) else {
                            partial = true;
                            continue;
                        };
                        if meta["session_id"].as_str() == Some(id)
                            && selected.replace(dir).is_some()
                        {
                            return Err(());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => dirs.push(dir),
                    Err(_) => partial = true,
                }
            }
        }
        let mut histories = Vec::new();
        for entry in fs::read_dir(selected.ok_or(())?).map_err(|_| ())? {
            let entry = entry.map_err(|_| ())?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if entry.file_type().map_err(|_| ())?.is_file()
                && name.starts_with("history_")
                && name.ends_with(".json")
            {
                histories.push((
                    entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .map_err(|_| ())?,
                    entry.path(),
                ));
            }
        }
        let mut messages = Vec::new();
        if let Some((_, path)) = histories.into_iter().max() {
            let history: Value =
                serde_json::from_slice(&fs::read(path).map_err(|_| ())?).map_err(|_| ())?;
            messages = project_history(id, &history)?;
        }
        Ok(
            json!({"messages":messages,"next_cursor":null,"backwards_cursor":null,"partial":partial}),
        )
    }
}
