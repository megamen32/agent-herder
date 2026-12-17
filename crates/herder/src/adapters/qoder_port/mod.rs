use super::{ahap_contract::Params, qoder::QoderReader};
use serde_json::{Value, json};
use std::collections::HashMap;
pub(crate) mod runtime;
pub use runtime::{serve, serve_claude};
#[cfg(test)]
mod tests;

type Sessions = HashMap<String, (Value, Vec<Value>)>;
enum Plan<'a> {
    Unavailable,
    Reply(Value),
    Set(&'a str),
    Stop,
    Run(Vec<&'a str>, u64, bool),
}
fn plan<'a>(
    method: &str,
    p: &'a Params,
    rows: &mut Sessions,
    model: Option<&'a str>,
    busy: bool,
    count: usize,
) -> Plan<'a> {
    use Plan::*;
    let id = p.id.as_deref().unwrap_or_default();
    let opts = p.options.as_ref().unwrap_or(&Value::Null);
    match method {
        "init" | "listModels" if busy || count >= 4 => Unavailable,
        "init" => Run(vec!["--version"], 10, false),
        "listModels" => Run(vec!["--list-models"], 3, false),
        "listSessions" => {
            let mut list: Vec<_> = rows
                .values_mut()
                .map(|r| r.0.take())
                .filter(|r| opts["cwd"].is_null() || opts["cwd"] == r["cwd"])
                .collect();
            list.sort_by(|a, b| b["lastActivity"].as_str().cmp(&a["lastActivity"].as_str()));
            Reply(Value::Array(list))
        }
        "stopSession" if busy => Stop,
        "stopSession" => Reply(control(Some("No owned CLI process"))),
        "getParent" => Reply(Value::Null),
        "listChildren" => Reply(json!([])),
        "getTranscript" => {
            Reply(rows.get(id).map_or(Value::Null, |r| super::claude::native::transcript(&r.1)))
        }
        "getSession" => Reply(rows.remove(id).map_or(Value::Null, |x| x.0)),
        "getSessionMessages" => Reply(rows.remove(id).map_or(Value::Null, |(_, mut msgs)| {
            let n = p.limit.unwrap_or(u32::MAX) as usize;
            Value::Array(msgs.split_off(msgs.len().saturating_sub(n)))
        })),
        _ if !rows.contains_key(id) => Reply(control(Some("CLI session not found"))),
        "resumeSession" => Reply(control(None)),
        "changeModel" => Set(p.model.as_deref().unwrap()),
        "sendMessage" => match resume_args(id, opts, model, busy, count) {
            Ok(args) => Run(args, 300, opts["queue"] == true),
            Err(e) => Reply(control(Some(e))),
        },
        _ => Unavailable,
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}
fn models(raw: &str) -> Vec<&str> {
    let mut out = vec![];
    for s in raw.lines().map(str::trim) {
        if s.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && s.chars().all(|c| c.is_ascii_alphanumeric() || "_./:+@-".contains(c))
            && !matches!(s.to_ascii_lowercase().as_str(), "model" | "models")
            && !out.contains(&s)
        {
            out.push(s)
        }
    }
    out
}
fn resume_args<'a>(
    id: &'a str,
    opts: &'a Value,
    model: Option<&'a str>,
    busy: bool,
    count: usize,
) -> Result<Vec<&'a str>, &'static str> {
    if busy || count >= 4 {
        return Err("CLI busy");
    }
    if opts
        .as_object()
        .unwrap()
        .keys()
        .any(|k| !matches!(k.as_str(), "message" | "queue" | "inputId" | "origin"))
    {
        return Err("Unsupported CLI options");
    }
    let message = opts["message"].as_str().ok_or("Missing message")?;
    let mut args = vec!["-p", message, "--resume", id, "--output-format", "json"];
    if let Some(m) = model.filter(|s| !s.is_empty()) {
        args.extend(["--model", m])
    }
    Ok(args)
}
fn control(error: Option<&str>) -> Value {
    match error {
        Some(e) => json!({"ok":false,"error":e}),
        None => json!({"ok":true}),
    }
}
fn project_session(
    id: &str,
    text: &str,
    cwd: &str,
    mtime: &str,
    host: &str,
    running: bool,
) -> Option<(Value, Vec<Value>)> {
    let status = if running { "running" } else { "stopped" };
    let mut info = json!({"id":id,"harness":"qoder","status":status,"title":"Untitled Qoder session","cwd":cwd,"hostId":host,"lastActivity":mtime,"needsPermission":false});
    let mut messages = vec![];
    for (i, line) in text.lines().enumerate() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        for (key, value) in [
            ("cwd", &row["cwd"]),
            ("lastActivity", &row["timestamp"]),
            ("model", &row["model"]),
            ("model", &row["message"]["model"]),
        ] {
            if value.is_string() {
                info[key] = value.clone()
            }
        }
        if let Some(msg) = QoderReader::message(&row, id, i) {
            messages.push(msg)
        }
    }
    let last = messages.iter().rev().find(|m| m["role"] == "assistant").or(messages.last())?;
    if let Some(first) = messages.iter().find(|m| m["role"] == "user") {
        info["title"] = json!(first["text"].as_str()?.chars().take(120).collect::<String>());
    }
    info["messageCount"] = messages.len().into();
    info["lastMessage"] = json!(last["text"].as_str()?.chars().take(300).collect::<String>());
    Some((info, messages))
}
