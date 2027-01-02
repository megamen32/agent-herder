//! Pure decisions and byte shapes for herder traffic carried by the host's meshd.
//!
//! meshd (github.com/megamen32/mesh-core) owns the iroh endpoint and the verified
//! roster. A caller posts `/v1/send` on the private Unix socket; the receiving
//! meshd writes `{"peer","task_id","body"}` to the socket mapped to the service
//! name and returns the one JSON document read back through EOF.
use crate::application::coordination::channel::key_hash;
use serde_json::{Value, json};
use super::super::compat;
use std::collections::BTreeSet;

/// Name under `[services]` in the receiver's meshd.toml.
pub const SERVICE: &str = "herder";
/// mesh-core `named_service::LIMIT`: each request and reply is bounded to 128 KiB.
pub const LIMIT: usize = 128 * 1024;
/// Answered by the herder service itself, without touching the owner, so a
/// caller can learn that a write will reach a herder before sending it.
pub const PING: &str = "meshd_ping";
/// Upper bound for a local socket response (mesh-core clients use the same).
pub const RESPONSE_LIMIT: usize = 1024 * 1024;

/// Why a meshd route did not produce the remote herder's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshdFailure {
    /// The local daemon socket is missing or refused: nothing was sent.
    Unavailable,
    /// The peer key is not in the local verified roster: nothing was sent.
    PeerUnknown,
    /// meshd accepted the request but the remote call failed or timed out; it may have run.
    SendFailed,
    /// The peer's meshd answers but no herder service replied to a ping: nothing was sent.
    NoService,
    /// The request does not fit the 128 KiB mesh-core bound: nothing was sent.
    TooLarge,
    /// The remote herder answered with an error code.
    Refused(&'static str),
    /// Bytes that are not a meshd or herder reply.
    Invalid,
}

impl MeshdFailure {
    pub fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "meshd_unavailable",
            Self::PeerUnknown => "meshd_peer_unknown",
            Self::SendFailed => "meshd_send_failed",
            Self::TooLarge => "meshd_request_too_large",
            Self::NoService => "meshd_no_herder_service",
            Self::Refused(code) => code,
            Self::Invalid => "meshd_invalid_response",
        }
    }
    /// True when the request certainly never left this host.
    pub fn before_dispatch(self) -> bool {
        matches!(self, Self::Unavailable | Self::PeerUnknown | Self::TooLarge | Self::NoService)
    }
}

/// What the caller does after the meshd route failed.
#[derive(Debug, PartialEq, Eq)]
pub enum AfterFailure {
    /// Use the explicit HTTPS/relay route, printing this warning.
    Fallback(String),
    /// Report this code; a second route could repeat a side effect or the peer refused.
    Fail(&'static str),
}

/// iroh endpoint IDs are 32-byte ed25519 keys printed as 64 lowercase hex digits.
pub fn is_endpoint_id(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Tools that only read. Anything else is treated as a possible side effect.
pub fn is_read_only(tool: &str) -> bool {
    tool == PING
        || tool.starts_with("discover_")
        || tool.starts_with("search_")
        || tool.ends_with("_list")
        || tool.ends_with("_get")
        || tool.ends_with("_status")
        || tool.ends_with("_read")
        || matches!(
            tool,
            "session_messages"
                | "session_last_assistant"
                | "session_context"
                | "session_inventory"
                | "session_recent"
                | "session_watch_snapshot"
                | "account_list"
        )
}

/// meshd keeps the last 32 replies per (caller, service, task_id); a reused key
/// returns the cached reply. Reads therefore get a fresh nonce, and a write
/// reuses the caller's idempotency key so a retry is coalesced, not repeated.
pub fn task_id(tool: &str, arguments: &Value, nonce: &str) -> String {
    let key = letter_key(tool, arguments).or_else(|| {
        ["idempotency_key", "idempotencyKey", "request_key", "requestKey", "client_request_id"]
            .iter()
            .find_map(|k| arguments.get(*k).and_then(Value::as_str).map(str::to_owned))
            .filter(|k| !k.trim().is_empty() && !is_read_only(tool))
    });
    let id = match key {
        Some(key) => format!("herder:{tool}:{key}"),
        None => format!("herder:{tool}:{nonce}"),
    };
    id.chars().take(256).collect()
}

/// A letter's key on the mail home: the same author, topic and nonce name one
/// letter, so a retry is coalesced. Lengths prefix author and topic, so no two
/// different letters share a key, and the hash keeps it whole within the limit.
fn letter_key(tool: &str, arguments: &Value) -> Option<String> {
    if tool != "mailbox_post" {
        return None;
    }
    let text = |field: &str| arguments.get(field).and_then(Value::as_str).unwrap_or("");
    let (me, topic, nonce) = (text("me"), text("topic"), text("nonce"));
    (!nonce.trim().is_empty())
        .then(|| key_hash(&format!("{}:{me}:{}:{topic}:{nonce}", me.len(), topic.len())))
}

/// Body of `POST /v1/send` on the local meshd socket.
pub fn send_body(peer: &str, task_id: &str, tool: &str, arguments: &Value) -> Result<Vec<u8>, MeshdFailure> {
    if !is_endpoint_id(peer) {
        return Err(MeshdFailure::PeerUnknown);
    }
    let bytes = serde_json::to_vec(&json!({
        "peer": peer, "service": SERVICE, "task_id": task_id,
        "body": {"tool": tool, "arguments": arguments, (compat::FIELD):compat::advertisement()},
    }))
    .map_err(|_| MeshdFailure::Invalid)?;
    if bytes.len() > LIMIT - 512 {
        return Err(MeshdFailure::TooLarge);
    }
    Ok(bytes)
}

/// A single HTTP/1.1 exchange, `Connection: close`, as the mesh-core socket expects.
pub fn http_request(method: &str, path: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!("{method} {path} HTTP/1.1\r\nHost: meshd\r\nConnection: close\r\n").into_bytes();
    if method == "POST" {
        out.extend_from_slice(
            format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()).as_bytes(),
        );
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

/// Status and JSON body of a complete `Connection: close` response.
pub fn parse_http_response(bytes: &[u8]) -> Result<(u16, Value), MeshdFailure> {
    let split = bytes.windows(4).position(|w| w == b"\r\n\r\n").ok_or(MeshdFailure::Invalid)?;
    let head = std::str::from_utf8(&bytes[..split]).map_err(|_| MeshdFailure::Invalid)?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("HTTP/1.1 "))
        .and_then(|rest| rest.get(..3))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or(MeshdFailure::Invalid)?;
    let mut body = &bytes[split + 4..];
    if let Some(length) = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim().eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().ok())?
    }) {
        body = body.get(..length).ok_or(MeshdFailure::Invalid)?;
    }
    let value = if body.is_empty() { Value::Null } else { serde_json::from_slice(body).map_err(|_| MeshdFailure::Invalid)? };
    Ok((status, value))
}

/// Peer IDs from `GET /v1/peers`.
pub fn parse_peers(status: u16, body: &Value) -> Result<BTreeSet<String>, MeshdFailure> {
    if status != 200 {
        return Err(MeshdFailure::Unavailable);
    }
    Ok(body["peers"]
        .as_array()
        .ok_or(MeshdFailure::Invalid)?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect())
}

/// Interprets the answer to `POST /v1/send`.
pub fn parse_send_reply(status: u16, body: &Value) -> Result<Value, MeshdFailure> {
    match status {
        200 => match body["ok"].as_bool() {
            Some(true) => Ok(body.get("result").cloned().unwrap_or(Value::Null)),
            Some(false) => Err(MeshdFailure::Refused(refusal_code(body["code"].as_str()))),
            None => Err(MeshdFailure::Invalid),
        },
        502 | 504 => Err(MeshdFailure::SendFailed),
        _ => Err(MeshdFailure::Invalid),
    }
}

/// Remote codes become the fixed codes the fleet cabinet already understands.
pub fn refusal_code(code: Option<&str>) -> &'static str {
    match code.unwrap_or("") {
        "legacy_tool_required" => crate::application::fleet::LEGACY_TOOL_REQUIRED,
        "fleet_permission_denied" | "unauthorized" | "permission_denied" | "meshd_peer_not_allowed" => {
            "fleet_permission_denied"
        }
        "human_stop_active" => "human_stop_active",
        "request_key_conflict" => "request_key_conflict",
        compat::UPDATE_LOCAL => compat::UPDATE_LOCAL,
        compat::UPDATE_REMOTE => compat::UPDATE_REMOTE,
        "invalid_request" => "invalid_request",
        "invalid_cursor" => "invalid_cursor",
        "unsupported" => "unsupported",
        "fleet_invalid_response" => "fleet_invalid_response",
        "owner_deadline" => "fleet_read_deadline",
        _ => "fleet_owner_refused",
    }
}

/// Fail open: a route that never dispatched, or a read, moves to the explicit
/// fallback with a warning. A write whose fate is unknown is reported instead,
/// because repeating it over HTTPS could run it twice.
pub fn after_failure(host: &str, tool: &str, failure: MeshdFailure, fallback: Option<&str>) -> AfterFailure {
    if let MeshdFailure::Refused(code) = failure {
        return AfterFailure::Fail(code);
    }
    match fallback {
        Some(route) if failure.before_dispatch() || is_read_only(tool) => AfterFailure::Fallback(format!(
            "[agent-herder] warning: meshd route to {host} failed ({}) for {tool}; using explicit {route} fallback",
            failure.code()
        )),
        _ => AfterFailure::Fail(failure.code()),
    }
}

/// One inbound call written by the local meshd to the herder service socket.
#[derive(Debug, PartialEq)]
pub struct Inbound {
    pub peer: String,
    pub task_id: String,
    pub tool: String,
    pub arguments: Value,
    pub protocol_version: Option<String>,
}

pub fn parse_inbound(bytes: &[u8]) -> Result<Inbound, &'static str> {
    if bytes.len() > LIMIT {
        return Err("invalid_request");
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "invalid_request")?;
    let peer = value["peer"].as_str().filter(|p| is_endpoint_id(p)).ok_or("invalid_request")?;
    let tool = value["body"]["tool"]
        .as_str()
        .filter(|t| !t.is_empty() && t.len() <= 128 && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .ok_or("invalid_request")?;
    Ok(Inbound {
        peer: peer.to_owned(),
        task_id: value["task_id"].as_str().unwrap_or("").to_owned(),
        tool: tool.to_owned(),
        protocol_version: value["body"][compat::FIELD]["protocolVersion"].as_str().map(str::to_owned),
        arguments: value["body"].get("arguments").cloned().unwrap_or_else(|| json!({})),
    })
}

/// meshd already admits only verified roster members. An explicit allowlist
/// narrows that further; without one every roster member is admitted.
pub fn admits(peer: &str, allowed: &BTreeSet<String>) -> bool {
    allowed.is_empty() || allowed.contains(peer)
}

/// Parses `AGENT_HERDER_MESHD_ALLOWED_PEERS` (comma or whitespace separated keys).
pub fn parse_allowed(raw: Option<&str>) -> BTreeSet<String> {
    raw.unwrap_or("")
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|p| is_endpoint_id(p))
        .map(str::to_owned)
        .collect()
}

pub(super) fn success_bytes(result: &Value) -> Vec<u8> {
    #[derive(serde::Serialize)]
    struct Success<'a> { ok: bool, result: &'a Value }
    serde_json::to_vec(&Success { ok: true, result }).unwrap_or_default()
}

/// The reply written back through the service socket; must stay within [`LIMIT`].
pub fn encode_reply(outcome: Result<Value, &str>) -> Vec<u8> {
    let encoded = match outcome {
        Ok(result) => Ok(success_bytes(&result)),
        Err(code) => serde_json::to_vec(&json!({"ok": false, "code": code})),
    }
    .unwrap_or_default();
    if encoded.len() > LIMIT {
        return serde_json::to_vec(&json!({"ok": false, "code": "fleet_reply_too_large"})).unwrap_or_default();
    }
    encoded
}

/// Local daemon socket candidates, most specific first: an explicit setting,
/// the system install of meshd, then the documented per-user locations.
pub fn socket_candidates(
    explicit: Option<&str>,
    user: Option<&str>,
    runtime_dir: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(path) = explicit.filter(|p| p.starts_with('/')) {
        out.push(path.to_owned());
        return out;
    }
    out.push("/var/lib/meshd/core.sock".into());
    if let Some(dir) = runtime_dir.filter(|d| d.starts_with('/')) {
        out.push(format!("{dir}/mesh-core/core.sock"));
    }
    if let Some(user) = user.filter(|u| !u.is_empty() && !u.contains('/')) {
        out.push(format!("/run/mesh-core-{user}/core.sock"));
    }
    out
}

/// `(name, node_id)` of every node in the verified roster from `GET /v1/status`.
pub fn parse_roster(status: u16, body: &Value) -> Result<Vec<(String, String)>, MeshdFailure> {
    if status != 200 {
        return Err(MeshdFailure::Unavailable);
    }
    Ok(body["roster"]["nodes"]
        .as_array()
        .ok_or(MeshdFailure::Invalid)?
        .iter()
        .filter_map(|n| Some((n["name"].as_str()?.to_owned(), n["node_id"].as_str().filter(|id| is_endpoint_id(id))?.to_owned())))
        .collect())
}

/// Finds the roster key of a herder host ID. Herder names hosts by their
/// hostname (`roomhacker-server-100`, `mac-mini-2012.lan`); the roster names
/// them briefly (`server-100`, `mac-mini`). A key itself is accepted as is.
pub fn resolve_node(host: &str, roster: &[(String, String)]) -> Option<String> {
    if is_endpoint_id(host) {
        return Some(host.to_owned());
    }
    let host = host.to_ascii_lowercase();
    let label = host.split('.').next().unwrap_or(&host);
    let short = label.strip_prefix("roomhacker-").unwrap_or(label);
    let exact = |name: &str| name == host || name == label || name == short;
    let prefix = |name: &str| short.strip_prefix(name).is_some_and(|rest| rest.starts_with('-'));
    let names = || roster.iter().map(|(n, id)| (n.to_ascii_lowercase(), id));
    names().find(|(n, _)| exact(n)).or_else(|| {
        let mut matches = names().filter(|(n, _)| prefix(n));
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    })
    .map(|(_, id)| id.clone())
}
