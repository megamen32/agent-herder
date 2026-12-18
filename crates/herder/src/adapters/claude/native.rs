pub(in crate::adapters) use super::web::request;
use crate::adapters::qoder::QoderReader;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug, PartialEq)]
pub(in crate::adapters) enum Route {
    Cli,
    Web,
    Both,
    Reject,
}

pub(in crate::adapters) fn route(method: &str, id: &str) -> Route {
    let reserved = id.starts_with("session_") || id.starts_with("cse_");
    match method {
        "listSessions" => Route::Both,
        "cancelTurn" if super::web::web_id(id) => Route::Web,
        "cancelTurn" => Route::Reject,
        "sendMessage" | "stopSession" if reserved => Route::Reject,
        _ if reserved => Route::Web,
        _ => Route::Cli,
    }
}

pub(in crate::adapters) fn raw(path: &Path, bytes: &[u8]) -> Value {
    json!({"bytes_base64":STANDARD.encode(bytes),"complete":true,"timestampCoverage":"native",
        "source":{"kind":"native-file","location":path.to_string_lossy(),"format":"jsonl"}})
}

pub(in crate::adapters) fn transcript(messages: &[Value]) -> Value {
    json!(
        messages
            .iter()
            .map(|m| {
                let role = if m["role"] == "user" { "User" } else { "Assistant" };
                format!(
                    "{role}: {}",
                    m["text"].as_str().unwrap_or_default().chars().take(2000).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    )
}

pub(super) fn message(mut row: Value, id: &str, index: usize) -> Option<Value> {
    if row["type"] == "human" {
        row["type"] = json!("user");
    }
    QoderReader::message(&row, id, index)
}

pub(in crate::adapters) fn project(
    id: &str,
    text: &str,
    time: &str,
    host: &str,
    running: bool,
) -> Option<(Value, Vec<Value>)> {
    let mut info = json!({"id":id,"harness":"claude","hostId":host,"needsPermission":false,
        "lastActivity":time,"status":if running {"running"} else {"stopped"}});
    let mut messages = vec![];
    for (i, line) in text.lines().enumerate() {
        let Ok(row) = serde_json::from_str::<Value>(line) else { continue };
        if row["sessionId"].as_str().is_some_and(|s| s != id) {
            continue;
        }
        for (key, value) in [
            ("cwd", &row["cwd"]),
            ("model", &row["message"]["model"]),
            ("lastActivity", &row["timestamp"]),
            ("title", &row["customTitle"]),
        ] {
            if value.as_str().is_some_and(|s| !s.is_empty()) {
                info[key] = value.clone();
            }
        }
        if let Some(m) = message(row, id, i) {
            messages.push(m);
        }
    }
    if !Path::new(info["cwd"].as_str()?).is_absolute() {
        return None;
    }
    if info["title"].is_null() {
        let title = messages.iter().find(|m| m["role"] == "user").and_then(|m| m["text"].as_str());
        info["title"] = json!(title.unwrap_or("Untitled session").chars().take(120).collect::<String>());
    }
    info["messageCount"] = messages.len().into();
    info["lastMessage"] = json!(messages.last()?["text"].as_str()?.chars().take(300).collect::<String>());
    Some((info, messages))
}
