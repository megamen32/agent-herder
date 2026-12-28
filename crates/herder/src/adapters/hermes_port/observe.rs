//! Observation-only bridge to `hermes mcp serve` (TS `StdioHermesToolClient` + `observe`).
//! Pure frame building and response decoding sit above the single process effect in `read_tool`.
//! Every failure fails open to `None`; the caller then answers like TS's catch path.
use super::rows::session_row;
use serde_json::{Value, json};
use std::{ffi::OsStr, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{ChildStdout, Command},
};

const DEADLINE: Duration = Duration::from_millis(2_500);
const INIT_ID: u64 = 1;
const CALL_ID: u64 = 2;

/// JSON-RPC `initialize` frame, as TS `ensureInitialized` sends it.
pub(super) fn init_frame() -> String {
    let frame = json!({
        "jsonrpc": "2.0", "id": INIT_ID, "method": "initialize",
        "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "agent-herder", "version": "0.1.0"}},
    });
    format!("{frame}\n")
}

/// The `notifications/initialized` notification that follows a successful `initialize`.
pub(super) fn initialized_frame() -> String {
    "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\",\"params\":{}}\n".to_string()
}

/// JSON-RPC `tools/call` frame for one public Hermes tool.
pub(super) fn call_frame(name: &str, args: &Value) -> String {
    let frame = json!({
        "jsonrpc": "2.0", "id": CALL_ID, "method": "tools/call",
        "params": {"name": name, "arguments": args},
    });
    format!("{frame}\n")
}

/// Decodes one stdout line when it answers request `id`; notifications and other ids are skipped.
pub(super) fn parse_response(line: &str, id: u64) -> Option<Value> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    (value["id"] == id).then_some(value)
}

/// TS `unwrap` + `resultJson` for a `tools/call` result: a text part holding JSON is the payload.
/// Tool errors, unparsable text, and an `error` field all yield `None`.
pub(super) fn payload(result: &Value) -> Option<Value> {
    if result["isError"] == true {
        return None;
    }
    let text = result["content"]
        .as_array()?
        .iter()
        .find(|part| part["type"] == "text")?
        .get("text")?
        .as_str()?;
    let value: Value = serde_json::from_str(text).ok()?;
    value
        .get("error")
        .is_none_or(Value::is_null)
        .then_some(value)
}

/// One request/response exchange with a fresh `hermes mcp serve` child, bounded by `DEADLINE`.
/// The child is killed on drop; no token from the Gateway environment is passed on.
pub(super) async fn read_tool(bin: &OsStr, name: &str, args: Value) -> Option<Value> {
    tokio::time::timeout(DEADLINE, exchange(bin, name, args))
        .await
        .ok()
        .flatten()
}

async fn exchange(bin: &OsStr, name: &str, args: Value) -> Option<Value> {
    let mut child = Command::new(bin)
        .args(["mcp", "serve"])
        .env_remove("AGENT_RESUME_HERMES_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let mut lines = BufReader::new(child.stdout.take()?).lines();
    stdin.write_all(init_frame().as_bytes()).await.ok()?;
    next_response(&mut lines, INIT_ID).await?;
    stdin.write_all(initialized_frame().as_bytes()).await.ok()?;
    stdin
        .write_all(call_frame(name, &args).as_bytes())
        .await
        .ok()?;
    let reply = next_response(&mut lines, CALL_ID).await?;
    payload(&reply["result"])
}

async fn next_response(lines: &mut Lines<BufReader<ChildStdout>>, id: u64) -> Option<Value> {
    while let Some(line) = lines.next_line().await.ok()? {
        if let Some(value) = parse_response(&line, id) {
            return Some(value);
        }
    }
    None
}

/// Where `getSession` answers from: the Gateway row, or the observed conversation.
#[derive(Debug, PartialEq)]
pub(super) enum SessionSource {
    Gateway(Value),
    Conversation,
}

/// Pure `getSession` routing. `read` is the Gateway row, or `None` when the lookup failed.
/// A missing or failed lookup falls back to `conversation_get` (TS catch path).
pub(super) fn session_source(read: Option<Value>) -> SessionSource {
    match read {
        Some(row) if !row.is_null() => SessionSource::Gateway(row),
        _ => SessionSource::Conversation,
    }
}

/// TS `getSession` observation fallback: a `conversation_get` result becomes a session row; errors and nulls are absent.
pub(crate) fn observed_session(conv: &Value, id: &str, cwd: &str, host: &str) -> Value {
    if conv.is_null() || truthy(&conv["error"]) {
        return Value::Null;
    }
    session_row(conv, id, cwd, host)
}

/// JS truthiness, as the TS `data.error ? ... : ...` check reads it.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_have_the_ts_shape() {
        let init: Value = serde_json::from_str(init_frame().trim()).unwrap();
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["id"], INIT_ID);
        assert_eq!(init["params"]["protocolVersion"], "2025-03-26");
        let note: Value = serde_json::from_str(initialized_frame().trim()).unwrap();
        assert_eq!(note["method"], "notifications/initialized");
        assert!(note.get("id").is_none());
        let call: Value =
            serde_json::from_str(call_frame("messages_read", &json!({"limit": 5})).trim()).unwrap();
        assert_eq!(call["id"], CALL_ID);
        assert_eq!(call["params"]["name"], "messages_read");
        assert_eq!(call["params"]["arguments"]["limit"], 5);
    }

    #[test]
    fn responses_match_only_their_own_id() {
        let cases = [
            (r#"{"jsonrpc":"2.0","id":2,"result":{}}"#, 2, true),
            (r#"{"jsonrpc":"2.0","id":2,"result":{}}"#, 1, false),
            (
                r#"{"jsonrpc":"2.0","method":"notifications/message"}"#,
                2,
                false,
            ),
            ("Initializing agent...", 2, false),
            ("  {\"id\":1,\"result\":null}  ", 1, true),
        ];
        for (line, id, found) in cases {
            assert_eq!(parse_response(line, id).is_some(), found, "{line}");
        }
    }

    #[test]
    fn payload_table() {
        let text = |t: &str| json!({"content": [{"type": "text", "text": t}]});
        let cases = [
            (
                text(r#"{"conversations":[{"session_key":"a"}]}"#),
                Some(json!({"conversations": [{"session_key": "a"}]})),
            ),
            (text(r#"{"error":"nope"}"#), None),
            (text("not json"), None),
            (
                json!({"isError": true, "content": [{"type": "text", "text": "{}"}]}),
                None,
            ),
            (json!({"content": [{"type": "image", "data": "x"}]}), None),
            (json!({"structuredContent": {"a": 1}}), None),
            (
                json!({"content": [{"type": "text", "text": "null"}]}),
                Some(Value::Null),
            ),
        ];
        for (result, expected) in cases {
            assert_eq!(payload(&result), expected, "{result}");
        }
    }

    #[tokio::test]
    async fn missing_binary_fails_open() {
        let missing = std::ffi::OsStr::new("/nonexistent/hermes-bin-for-test");
        assert_eq!(
            read_tool(missing, "conversations_list", json!({"limit": 1})).await,
            None
        );
    }

    #[test]
    fn observed_session_table() {
        let conv = json!({"session_key":"agent:a","display_name":"Named","updated_at":"2026-12-20T00:00:00Z"});
        assert_eq!(
            observed_session(&conv, "agent:a", "/w", "h"),
            session_row(&conv, "agent:a", "/w", "h")
        );
        assert_eq!(
            observed_session(&json!({"error":"gone"}), "agent:a", "/w", "h"),
            Value::Null
        );
        assert_eq!(
            observed_session(&json!({"error":1}), "agent:a", "/w", "h"),
            Value::Null
        );
        assert_eq!(
            observed_session(&json!({"error":false}), "agent:a", "/w", "h"),
            session_row(&json!({"error":false}), "agent:a", "/w", "h")
        );
        assert_eq!(
            observed_session(&Value::Null, "agent:a", "/w", "h"),
            Value::Null
        );
    }

    #[test]
    fn session_source_table() {
        let row = json!({"id":"agent:a","harness":"hermes"});
        let cases = [
            (Some(row.clone()), SessionSource::Gateway(row)),
            (Some(Value::Null), SessionSource::Conversation),
            (None, SessionSource::Conversation),
        ];
        for (read, expected) in cases {
            assert_eq!(session_source(read.clone()), expected, "{read:?}");
        }
    }
}
