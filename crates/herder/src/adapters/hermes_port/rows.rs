//! Pure TS-parity projection of Hermes rows (`src/adapters/hermes/adapter.ts`:
//! `iso`, `toSession`, the `getSessionMessages` mapping and `getTranscript`).
//! No I/O: every input arrives as an argument, every output is a value.
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

const EPOCH: &str = "1970-01-01T00:00:00.000Z";

fn nonempty(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn millis(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn put(obj: &mut Value, key: &str, value: Option<Value>) {
    if let Some(v) = value {
        obj[key] = v;
    }
}

fn string(v: &Value) -> Option<Value> {
    v.as_str().map(|s| json!(s))
}

fn number(v: &Value) -> Option<Value> {
    v.is_number().then(|| v.clone())
}

/// TS `iso`: numbers are Unix seconds, non-empty strings pass through, anything else is the epoch.
pub(crate) fn iso(value: &Value) -> String {
    match value {
        Value::Number(n) => n
            .as_f64()
            .and_then(|s| DateTime::<Utc>::from_timestamp_millis((s * 1000.0) as i64))
            .map_or_else(|| EPOCH.to_string(), millis),
        Value::String(s) if !s.is_empty() => s.clone(),
        _ => EPOCH.to_string(),
    }
}

/// TS `toSession` for one `conversations_list` / `conversation_get` row.
/// `fallback_id` is used when the row has no `session_key` (TS `getSession` path).
pub(crate) fn session_row(row: &Value, fallback_id: &str, cwd: &str, host: &str) -> Value {
    let id = nonempty(&row["session_key"])
        .unwrap_or(fallback_id)
        .to_string();
    let title = nonempty(&row["display_name"])
        .or(nonempty(&row["chat_name"]))
        .unwrap_or(&id)
        .to_string();
    let created = row["created_at"]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| json!(millis(t.with_timezone(&Utc))));
    let origin: serde_json::Map<String, Value> = ["platform", "chat_id", "thread_id", "chat_type"]
        .iter()
        .filter_map(|k| string(&row[*k]).map(|v| (k.to_string(), v)))
        .collect();
    let mut meta = json!({
        "transport": "hermes-mcp",
        "sessionKey": id,
        "origin": origin,
        "lineage": {"kind": "unknown", "reason": "Hermes MCP does not expose session parent/child lineage"},
        "history": {"source": "live-cache", "complete": false, "warning": "Public Hermes MCP exposes rendered messages, not native session export"},
    });
    put(&mut meta, "createdAt", created);
    put(&mut meta, "sessionId", string(&row["session_id"]));
    put(&mut meta, "platform", string(&row["platform"]));
    put(&mut meta, "chatId", string(&row["chat_id"]));
    put(
        &mut meta,
        "billing_provider",
        string(&row["billing_provider"]),
    );
    for key in [
        "input_tokens",
        "output_tokens",
        "total_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
    ] {
        put(&mut meta, key, number(&row[key]));
    }
    put(
        &mut meta,
        "hermes_estimated_cost_usd",
        number(&row["estimated_cost_usd"]),
    );
    let mut session = json!({
        "id": id,
        "harness": "hermes",
        "status": "idle",
        "title": title,
        "cwd": cwd,
        "hostId": host,
        "lastActivity": iso(&row["updated_at"]),
        "needsPermission": false,
        "meta": meta,
    });
    put(&mut session, "model", string(&row["model"]));
    put(&mut session, "costUsd", number(&row["actual_cost_usd"]));
    session
}

/// TS `listSessions` observed branch: only rows with a non-empty `session_key` are listed.
pub(crate) fn observed_sessions(rows: &[Value], cwd: &str, host: &str) -> Vec<Value> {
    rows.iter()
        .filter(|row| nonempty(&row["session_key"]).is_some())
        .map(|row| session_row(row, "", cwd, host))
        .collect()
}

/// TS `getSessionMessages` mapping of one `messages_read` row.
pub(crate) fn observed_message(session: &str, index: usize, row: &Value) -> Value {
    let id = match &row["id"] {
        Value::Number(n) if n.as_f64() != Some(0.0) => n.to_string(),
        v => nonempty(v).map_or_else(|| format!("{session}:{index}"), str::to_string),
    };
    let text = row["content"].as_str().unwrap_or("");
    let mut message = json!({
        "id": id,
        "role": nonempty(&row["role"]).unwrap_or("system"),
        "text": text,
        "parts": [{"type": "text", "text": text}],
    });
    put(
        &mut message,
        "timestamp",
        (!row["timestamp"].is_null()).then(|| json!(iso(&row["timestamp"]))),
    );
    message
}

/// TS `getTranscript`: `role: text` lines joined with newlines.
pub(crate) fn transcript(messages: &[Value]) -> String {
    messages
        .iter()
        .map(|m| {
            format!(
                "{}: {}",
                m["role"].as_str().unwrap_or("undefined"),
                m["text"].as_str().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_table() {
        for (input, expected) in [
            (json!(1700000000), "2023-11-14T22:13:20.000Z"),
            (json!(0), EPOCH),
            (json!("2024-01-02T03:04:05Z"), "2024-01-02T03:04:05Z"),
            (json!(""), EPOCH),
            (json!(null), EPOCH),
            (json!(true), EPOCH),
        ] {
            assert_eq!(iso(&input), expected, "input {input}");
        }
    }

    #[test]
    fn session_row_table() {
        let full = json!({
            "session_key": "agent:home:1", "session_id": "native-1", "platform": "telegram",
            "chat_id": "42", "thread_id": "7", "chat_type": "group",
            "display_name": "Ops", "chat_name": "ignored", "updated_at": 1700000000,
            "created_at": "2024-01-02T03:04:05Z", "model": "gpt-x", "billing_provider": "openai",
            "input_tokens": 3, "output_tokens": 4, "total_tokens": 7,
            "cache_read_tokens": 1, "cache_write_tokens": 2,
            "estimated_cost_usd": 0.5, "actual_cost_usd": 0.25
        });
        let row = session_row(&full, "", "/w", "local");
        assert_eq!(row["id"], "agent:home:1");
        assert_eq!(row["harness"], "hermes");
        assert_eq!(row["status"], "idle");
        assert_eq!(row["title"], "Ops");
        assert_eq!(row["cwd"], "/w");
        assert_eq!(row["hostId"], "local");
        assert_eq!(row["lastActivity"], "2023-11-14T22:13:20.000Z");
        assert_eq!(row["model"], "gpt-x");
        assert_eq!(row["costUsd"], 0.25);
        assert_eq!(row["needsPermission"], false);
        assert!(row.get("messageCount").is_none());
        assert_eq!(row["meta"]["createdAt"], "2024-01-02T03:04:05.000Z");
        assert_eq!(row["meta"]["sessionId"], "native-1");
        assert_eq!(row["meta"]["sessionKey"], "agent:home:1");
        assert_eq!(row["meta"]["origin"]["chat_id"], "42");
        assert_eq!(row["meta"]["billing_provider"], "openai");
        assert_eq!(row["meta"]["total_tokens"], 7);
        assert_eq!(row["meta"]["hermes_estimated_cost_usd"], 0.5);
        assert_eq!(row["meta"]["transport"], "hermes-mcp");
        assert_eq!(row["meta"]["lineage"]["kind"], "unknown");
    }

    #[test]
    fn session_row_fallbacks_and_omissions() {
        let bare = json!({"chat_name": "", "session_key": ""});
        let row = session_row(&bare, "agent:x", "/", "h");
        assert_eq!(row["id"], "agent:x");
        assert_eq!(row["title"], "agent:x");
        assert_eq!(row["lastActivity"], EPOCH);
        assert!(row.get("model").is_none());
        assert!(row.get("costUsd").is_none());
        assert!(row["meta"].get("createdAt").is_none());
        assert!(row["meta"].get("input_tokens").is_none());
        assert!(row["meta"].get("sessionId").is_none());
        let bad_date = json!({"created_at": "not a date", "display_name": "T"});
        assert!(
            session_row(&bad_date, "a", "/", "h")["meta"]
                .get("createdAt")
                .is_none()
        );
        assert_eq!(session_row(&bad_date, "a", "/", "h")["title"], "T");
    }

    #[test]
    fn observed_sessions_lists_only_keyed_rows() {
        let rows = vec![
            json!({"session_key": "agent:a"}),
            json!({"session_key": ""}),
            json!({"display_name": "no key"}),
        ];
        let listed = observed_sessions(&rows, "/w", "local");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["id"], "agent:a");
        assert!(observed_sessions(&[], "/w", "local").is_empty());
    }

    #[test]
    fn observed_message_table() {
        let cases = [
            (
                json!({"id": 9, "role": "user", "timestamp": 1700000000, "content": "hi"}),
                "9",
                Some("2023-11-14T22:13:20.000Z"),
                "user",
                "hi",
            ),
            (
                json!({"id": "m-1", "role": "assistant", "content": "yo"}),
                "m-1",
                None,
                "assistant",
                "yo",
            ),
            (
                json!({"id": 0, "timestamp": ""}),
                "s:3",
                Some(EPOCH),
                "system",
                "",
            ),
            (json!({"id": ""}), "s:3", None, "system", ""),
            (json!({}), "s:3", None, "system", ""),
        ];
        for (row, id, ts, role, text) in cases {
            let m = observed_message("s", 3, &row);
            assert_eq!(m["id"], id, "row {row}");
            assert_eq!(m["role"], role, "row {row}");
            assert_eq!(m["text"], text, "row {row}");
            assert_eq!(m["parts"], json!([{"type": "text", "text": text}]));
            match ts {
                Some(t) => assert_eq!(m["timestamp"], t),
                None => assert!(m.get("timestamp").is_none(), "row {row}"),
            }
        }
    }

    #[test]
    fn transcript_table() {
        let msgs = vec![
            json!({"role": "user", "text": "hi"}),
            json!({"role": "assistant", "text": ""}),
            json!({"role": "system"}),
        ];
        assert_eq!(transcript(&msgs), "user: hi\nassistant: \nsystem: ");
        assert_eq!(transcript(&[]), "");
    }
}
