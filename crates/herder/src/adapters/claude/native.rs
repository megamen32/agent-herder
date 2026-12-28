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
    let reserved = ["session_", "cse_", "chan_", "cmsg_"].iter().any(|kind| id.starts_with(kind));
    match method {
        "listSessions" => Route::Both,
        "cancelTurn" if super::web::web_id(id) => Route::Web,
        "cancelTurn" => Route::Reject,
        "sendMessage" | "stopSession" if reserved => Route::Reject,
        "listHistory" => Route::Web,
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

/// In a claude.ai project the agent speaks to people through these tool calls;
/// its plain text there is a private note.
fn spoken(name: &str, input: &Value) -> Option<String> {
    let field = |key: &str| input[key].as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned);
    match name {
        "mcp__hearthbot__post_message" => field("text"),
        "mcp__hearthbot__request_decision" => {
            let labels = input["options"].as_array().into_iter().flatten();
            let options = labels.filter_map(|o| Some(format!("- {}", o["label"].as_str()?)));
            let question = field("question")?;
            Some(std::iter::once(question).chain(field("context")).chain(options).collect::<Vec<_>>().join("\n"))
        }
        _ => None,
    }
}

/// The other calls of a row: what the agent did, by name and input.
pub(super) fn unspoken(row: &Value) -> impl Iterator<Item = (&str, &Value)> {
    row["message"]["content"].as_array().into_iter().flatten().filter_map(|part| {
        let name = part["name"].as_str().filter(|_| part["type"] == "tool_use")?;
        spoken(name, &part["input"]).is_none().then_some((name, &part["input"]))
    })
}

/// Turns the calls an agent speaks through into text parts, in their order.
fn speak(row: &mut Value) {
    for part in row["message"]["content"].as_array_mut().into_iter().flatten() {
        if part["type"] == "tool_use"
            && let Some(text) = spoken(part["name"].as_str().unwrap_or_default(), &part["input"])
        {
            *part = json!({"type":"text","text":text});
        }
    }
}

fn payload_has_text(row: &Value) -> bool {
    row["text"].as_str().is_some_and(|s| !s.trim().is_empty())
        || row["message"]["content"].as_str().is_some_and(|s| !s.trim().is_empty())
        || row["message"]["content"].as_array().is_some_and(|parts| {
            parts.iter().any(|part| part["type"] == "text" && part["text"].as_str().is_some_and(|s| !s.trim().is_empty()))
        })
}

pub(super) fn mark_result_events_in_place(events: &mut [Value], pending: &mut Option<bool>) {
    for event in events {
        let payload = &mut event["payload"];
        if payload["type"] == "result" {
            *pending = Some(payload["is_error"] == true);
            continue;
        }
        if matches!(payload["type"].as_str(), Some("user" | "tool_result")) || payload["message"]["role"] == "user" {
            *pending = None;
            continue;
        }
        if (payload["type"] == "assistant" || payload["type"] == "post_message") && pending.is_some() && payload_has_text(payload) {
            let failed = pending.take().unwrap_or(false);
            payload["endTurn"] = json!(true);
            payload["completionStatus"] = json!(if failed { "failed" } else { "finished_successfully" });
        }
    }
}

#[cfg(test)]
pub(super) fn mark_result_events(mut events: Vec<Value>) -> Vec<Value> {
    let mut pending = None;
    mark_result_events_in_place(&mut events, &mut pending);
    events
}

pub(super) fn message(mut row: Value, id: &str, index: usize) -> Option<Value> {
    if row["type"] == "human" {
        row["type"] = json!("user");
    }
    if row["type"] == "assistant" {
        speak(&mut row);
    }
    let mut output = QoderReader::message(&row, id, index)?;
    for key in ["endTurn", "completionStatus"] {
        if !row[key].is_null() {
            output[key] = row[key].clone();
        }
    }
    Some(output)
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
