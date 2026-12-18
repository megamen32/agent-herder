//! MiniMax V2 read-only AHAP profile. Historical rows never prove a turn.
use crate::adapters::ahap_dispatch::{Call, Fault, Profile, stdio};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
mod port;
pub use port::serve;
const FAILED: Fault = Fault { code: -32000, message: "MiniMax read unavailable", data: None };
type Read = Result<Value, Fault>;
fn valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}
fn identity(id: &str, row: &Value) -> Result<(), Fault> {
    (valid(id) && row["session_id"] == id)
        .then_some(())
        .ok_or(Fault { message: "minimax_native_session_identity_mismatch", ..FAILED })
}
fn continuation(body: &Value) -> Result<u64, Fault> {
    body["state"].as_u64().filter(|n| *n <= 3).ok_or(FAILED)
}
fn pid(s: &str) -> Option<i32> {
    let (n, _) = s.strip_prefix("turn-lease:")?.split_once(':')?;
    n.parse::<i32>().ok().filter(|p| *p > 0 && n.bytes().all(|b| b.is_ascii_digit()))
}
fn workspace<'a>(id: &str, row: &'a Value) -> Option<&'a str> {
    identity(id, row).ok()?;
    row["workspace_dir"].as_str().filter(|s| {
        row["runtime"] == "pi-agent" && row["archived"] == 0 && s.starts_with('/') && !s.chars().any(char::is_control)
    })
}
fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
fn clip(s: &str, n: usize) -> String {
    if s.chars().nth(n).is_some() { s.chars().take(n - 1).chain(['…']).collect() } else { s.into() }
}
fn system(s: &str) -> bool {
    let s = s.trim_start().to_ascii_lowercase();
    s.starts_with("[system]") || s.starts_with("<system>")
}
fn goal(prompt: &str) -> String {
    let mut text = prompt.to_string();
    if system(prompt) {
        let mut blocks = Vec::<String>::new();
        for line in prompt.lines() {
            if line.trim().eq_ignore_ascii_case("[user]") {
                blocks.push(String::new());
            } else if let Some(b) = blocks.last_mut() {
                b.push_str(line);
                b.push('\n');
            }
        }
        let source = if blocks.is_empty() { vec![prompt.to_owned()] } else { blocks.clone() };
        let marker = "текущая реплика:";
        text = source
            .iter()
            .find_map(|b| {
                let mut lines = b.lines();
                let line = lines.find(|l| l.trim_start().to_lowercase().starts_with(marker))?;
                Some(format!("{} {}", &line.trim_start()[marker.len()..], lines.collect::<Vec<_>>().join(" ")))
            })
            .or_else(|| {
                blocks.into_iter().find(|b| {
                    let s = b.trim().to_lowercase();
                    !s.is_empty()
                        && !system(&s)
                        && ![
                            "[",
                            "{",
                            "частичная сохранённая память",
                            "частичные l2-сводки",
                            "предыдущий собственный разговор",
                            "предыдущие реплики",
                        ]
                        .iter()
                        .any(|p| s.starts_with(p))
                })
            })
            .unwrap_or_default();
    }
    clip(
        &text
            .split(|c: char| c.is_control() || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        160,
    )
}
fn thread_goal(row: &Value) -> Value {
    let field = |key: &str| row[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| clip(s, 2000));
    let mut g = json!({"sessionId":row["id"],"objective":field("objective").unwrap_or_default(),"status":field("status").unwrap_or_default(),"updatedAt":iso(row["updated"].as_i64().unwrap_or_default())});
    if let Some(result) = ["verification", "proposal", "reason"].into_iter().find_map(field) {
        g["result"] = json!(result);
    }
    g
}
fn session(row: &Value, state: Option<u64>, host: &str, now: i64) -> Value {
    let id = &row["session_id"];
    let title = row["title"].as_str().map(str::trim).filter(|s| !s.is_empty() && !system(s));
    let label = title.map(String::from).unwrap_or_else(|| goal(row["first"].as_str().unwrap_or_default()));
    let running = matches!(state, None | Some(2)); // None is a verified runtime lease.
    let updated = row["updated_at"].as_i64().or(row["created_at"].as_i64()).unwrap_or(now);
    let mut meta = json!({"activityEvidence":if state.is_some(){"native_active_turn"}else{"native_runtime_turn_lease"},
        "activityObservedAt":iso(now),"activityExpiresAt":iso((now+15000).min(row["expires"].as_i64().unwrap_or(i64::MAX))),
        "nativeAgentName":row["agent_name"],"nativeStatusType":row["status"]["status_type"]});
    if let Some(n) = state {
        meta["nativeContinuationState"] = json!(n);
    }
    if let Some(p) = row["parent_session_id"].as_str() {
        meta["parentSessionId"] = json!(p);
        meta["lineageKind"] = json!("subagent");
    }
    if label.is_empty() {
        meta["metadataUnavailable"] = json!(true);
    } else {
        meta["goalSource"] = json!(if title.is_some() { "runtime_state" } else { "runtime_first_message" });
    }
    if row["thread"].is_object() {
        meta["threadGoal"] = thread_goal(&row["thread"]);
    }
    let mut out = json!({"id":id,"harness":"minimax-code","hostId":host,"cwd":row["workspace_dir"].as_str().unwrap_or_default(),
        "title":if label.is_empty(){id.clone()}else{json!(label)},"lastActivity":iso(updated),"needsPermission":state==Some(3),
        "status":if running{"running"}else{"idle"},"meta":meta});
    if let Some(m) = row["model"]["model_id"].as_str() {
        out["model"] = json!(m);
    }
    out
}
fn messages(id: &str, body: &Value, limit: usize) -> Read {
    let rows = body.as_array().ok_or(FAILED)?;
    if rows.iter().any(|r| !r.is_object() || r.get("session_id").is_some_and(|s| s != id)) {
        return Err(Fault { message: "minimax_native_message_identity_mismatch", ..FAILED });
    }
    let mut result = vec![];
    for r in &rows[rows.len().saturating_sub(limit)..] {
        let text = match &r["msg_content"] {
            Value::String(s) => s.clone(),
            Value::Array(a) => {
                a.iter().filter_map(|p| p.as_str().or_else(|| p["text"].as_str())).collect::<Vec<_>>().join("\n")
            }
            _ => continue,
        };
        if text.trim().is_empty() {
            continue;
        }
        let text = clip(&text, 65536);
        let role = r["role"].as_str().filter(|s| matches!(*s, "user" | "assistant" | "tool")).unwrap_or("system");
        let mut m = json!({"id":r["msg_id"].as_str().unwrap_or_default(),"role":role,"text":text,"parts":[{"type":"text","text":text}]});
        if let Some(t) = r["turn_id"].as_str() {
            m["turnId"] = json!(t);
        }
        if let Some(t) = r["timestamp"].as_i64() {
            m["timestamp"] = json!(iso(t));
        }
        result.push(m);
    }
    Ok(Value::Array(result))
}
fn snapshot(mut rows: Vec<Value>, complete: bool, at: i64) -> Read {
    let before = rows.len();
    rows.retain(|r| {
        r["meta"]["activityExpiresAt"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|t| t.timestamp_millis() > at)
    });
    if rows.is_empty() && (!complete || before != 0) {
        return Err(Fault { message: "minimax_active_runtime_unavailable", ..FAILED });
    }
    Ok(Value::Array(rows))
}
fn proven(row: &Value, expires: i64, at: i64, alive: bool) -> bool {
    alive && expires > at && row["session_id"].as_str().is_some_and(valid)
}
#[cfg(test)]
mod tests;
