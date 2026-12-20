//! Pure ZCode event core for the AHAP observer. Classifies native session
//! events, normalizes `onDynamicSessionEvent` payloads, builds process
//! lifecycle events, and chooses which sessions to listen to. No I/O and no
//! clock: callers pass `fallback_at` and every observed row.
use crate::adapters::ahap_contract::{AgentStatus, EventKind, HarnessEvent, Object};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

pub const HARNESS: &str = "zcode";
pub const TRANSPORT: &str = "app-server-events";
pub const LISTEN_CHANNEL: &str = "zcode-agent";
pub const LISTEN_EVENT: &str = "onDynamicSessionEvent";

pub fn classify(native: &str) -> (EventKind, Option<AgentStatus>) {
    use AgentStatus::{Error, Idle, NeedsInput, Running};
    let lower = native.to_ascii_lowercase();
    let s = lower.as_str();
    if ordered(s, &["task", "turn"], &["start", "running", "begin"]) {
        (EventKind::TurnStarted, Some(Running))
    } else if ordered(
        s,
        &["task", "turn"],
        &["complete", "success", "finish", "done"],
    ) {
        (EventKind::TurnCompleted, Some(Idle))
    } else if ordered(s, &["task", "turn"], &["error", "fail"]) {
        (EventKind::TurnFailed, Some(Error))
    } else if ordered(s, &["permission"], &["request", "ask", "pending"])
        || ordered(s, &["elicitation"], &["request"])
    {
        (EventKind::PermissionRequested, Some(NeedsInput))
    } else if ordered(s, &["permission"], &["response", "resolve"])
        || ordered(s, &["elicitation"], &["response"])
    {
        (EventKind::PermissionResolved, Some(Running))
    } else if ["message", "text", "reasoning", "tool", "delta", "stream"]
        .iter()
        .any(|w| s.contains(w))
    {
        (EventKind::MessageUpdated, None)
    } else if ordered(s, &["session"], &["closed", "deleted"]) {
        (EventKind::SessionDeleted, None)
    } else {
        (EventKind::SessionUpdated, None)
    }
}

/// `(a|b).*(x|y)` over a lowercased native type: a `first` word followed later
/// by a `then` word.
fn ordered(s: &str, first: &[&str], then: &[&str]) -> bool {
    first.iter().any(|f| {
        s.match_indices(f)
            .any(|(i, _)| then.iter().any(|t| s[i + f.len()..].contains(t)))
    })
}

fn text(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// Native session event: a `session.event` envelope, or a bare event with a
/// type and an event id. Anything else is a generic task event.
fn native_event(payload: &Value) -> Option<&Value> {
    if payload["type"] == "session.event" && payload["event"].is_object() {
        return Some(&payload["event"]);
    }
    (payload["type"].is_string() && payload["eventId"].is_string()).then_some(payload)
}

/// Epoch milliseconds or RFC 3339, rendered as ISO with milliseconds.
fn exact_timestamp(v: &Value) -> Option<String> {
    let at: DateTime<Utc> = match v {
        Value::Number(n) => n
            .as_f64()
            .filter(|x| x.is_finite() && *x > 0.0)
            .and_then(|x| DateTime::from_timestamp_millis(x as i64))?,
        Value::String(s) => DateTime::parse_from_rfc3339(s.trim())
            .ok()?
            .with_timezone(&Utc),
        _ => return None,
    };
    Some(at.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// Normalizes one `onDynamicSessionEvent` payload. Snapshots are not events.
/// `fallback_at` is used when the payload has no usable timestamp.
pub fn normalize(session_id: &str, payload: &Value, fallback_at: &str) -> Option<HarnessEvent> {
    if payload["type"] == "snapshot" {
        return None;
    }
    let raw = native_event(payload);
    let root = raw.unwrap_or(payload);
    let native = text(&root["type"]).unwrap_or("task.event");
    let (kind, status) = classify(native);
    let inner = &root["payload"];
    let stamp = match raw {
        Some(r) if !r["timestamp"].is_null() => &r["timestamp"],
        _ => &payload["timestamp"],
    };
    let at = exact_timestamp(stamp).unwrap_or_else(|| fallback_at.to_owned());

    let mut data = Object::new();
    data.insert("nativeType".into(), json!(native));
    if [&inner["executionKind"], &inner["kind"], &inner["turnKind"]]
        .iter()
        .any(|v| text(v) == Some("compact"))
    {
        data.insert("maintenance".into(), json!("compact"));
    }
    let input = [&root["inputId"], &inner["inputId"], &payload["inputId"]]
        .into_iter()
        .find_map(text);
    if let Some(v) = input {
        data.insert("inputId".into(), json!(v));
    }
    let optional = [
        (
            "nativeResultType",
            text(&inner["resultType"]).or(text(&payload["stopReason"])),
        ),
        ("nativeEventId", raw.and_then(|r| text(&r["eventId"]))),
        (
            "turnId",
            raw.and_then(|r| text(&r["turnId"]))
                .or(text(&payload["turnId"])),
        ),
        ("inputSource", text(&inner["inputSource"])),
        ("messageId", text(&inner["messageId"])),
    ];
    for (key, value) in optional {
        if let Some(v) = value {
            data.insert(key.into(), json!(v));
        }
    }
    if let Some(seq) = raw.map(|r| &r["seq"]).filter(|v| v.is_number()) {
        data.insert("nativeEventSeq".into(), seq.clone());
    }
    Some(HarnessEvent {
        kind,
        harness: HARNESS.into(),
        session_id: Some(session_id.into()),
        at: Some(at),
        native_type: Some(native.into()),
        status,
        message_id: None,
        permission_id: None,
        completion_state: None,
        data: Some(data),
    })
}

fn lifecycle(kind: EventKind, at: &str, data: Value) -> HarnessEvent {
    HarnessEvent {
        kind,
        harness: HARNESS.into(),
        session_id: None,
        at: Some(at.into()),
        native_type: None,
        status: None,
        message_id: None,
        permission_id: None,
        completion_state: None,
        data: serde_json::from_value(data).ok(),
    }
}

pub fn connected(at: &str) -> HarnessEvent {
    lifecycle(
        EventKind::ProcessConnected,
        at,
        json!({"transport": TRANSPORT}),
    )
}

pub fn disconnected(at: &str, reason: Option<&str>) -> HarnessEvent {
    let mut data = json!({"transport": TRANSPORT});
    if let Some(reason) = reason {
        data["error"] = json!(reason);
    }
    lifecycle(EventKind::ProcessDisconnected, at, data)
}

/// Sessions worth a live listener: active ones only, unique and sorted.
pub fn listen_targets(rows: &[(String, AgentStatus)]) -> Vec<String> {
    let mut ids: Vec<String> = rows
        .iter()
        .filter(|(id, status)| {
            !id.trim().is_empty()
                && matches!(status, AgentStatus::Running | AgentStatus::NeedsInput)
        })
        .map(|(id, _)| id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// A session that still needs a live listener: non-blank and not registered yet.
pub fn needs_listener(registered: &[String], id: &str) -> bool {
    !id.trim().is_empty() && !registered.iter().any(|known| known == id)
}

/// Native event sequence of a readSession snapshot; listeners start after it.
pub fn baseline_seq(snapshot: &Value) -> u64 {
    snapshot["runtime"]["eventSeq"].as_u64().unwrap_or(0)
}

pub fn listen_args(session_id: &str, workspace: &Value, after_seq: u64) -> Value {
    json!({
        "workspacePath": workspace["workspacePath"],
        "workspaceIdentity": workspace["workspaceIdentity"],
        "sessionId": session_id,
        "deliveryKind": "replayable",
        "afterSeq": after_seq,
        "includeSnapshot": true,
    })
}
