//! ZCode permission decisions for the AHAP observer: `respondPermission`,
//! `setPermissions` and `getPermissionState`. Ported from TS
//! `ZcodeAdapter` (zcode.ts 3026-3105). Every function here is pure: it takes
//! observed JSON and returns a decision or a reply. Native calls, clocks and
//! host names live in `permission_rpc.rs`.
use super::archive::{Failure, rpc_failure};
use super::connection::ZcodeConnectionError;
use serde_json::{Value, json};
use std::time::Duration;

#[cfg(test)]
mod tests;

pub const NATIVE_HARNESS: &str = "zcode";
pub const NATIVE_METHOD: &str = "zcode-agent.respondPermission";
pub const YOLO: &str = "yolo";

/// Shared budget for `setPermissions`: four native stages of at most 5s each.
pub const MODE_BUDGET: Duration = Duration::from_secs(20);
/// Outer bound for observer reads; mutations are bounded by their stages.
const READ_DEADLINE: Duration = Duration::from_secs(15);

pub const PER_TOOL_RULES: &str =
    "ZCode exposes native mode switching, not per-tool permission rules";
pub const MODE_REQUIRED: &str = "A native permission mode is required";
pub const IDENTITY: &str = "Native session identity mismatch";
pub const PENDING: &str = "A native permission request is pending; resolve that exact request separately before changing mode";
pub const NOT_CONFIRMED: &str =
    "ZCode did not confirm the requested permission mode for this session";
pub const READBACK: &str = "ZCode permission mode readback did not match the request";
pub const TARGET: &str = "ZCode session workspace is not in the local index; nothing was changed";
pub const REJECTED: &str = "ZCode permission request rejected by the native task service";
pub const NOT_ATTEMPTED: &str = "ZCode permission request not attempted; nothing was changed";
pub const UNKNOWN: &str =
    "ZCode permission request outcome unknown; reread getPermissionState before retrying";

/// Native option for one respond call. A deny never remembers.
pub fn option_id(deny: bool, remember: bool) -> &'static str {
    match (deny, remember) {
        (true, _) => "deny",
        (false, true) => "allowAlways",
        (false, false) => "allowOnce",
    }
}

/// Native mode for a setPermissions request, or the refusal message. Per-tool
/// rules are refused first, then a missing mode, then any unknown mode.
pub fn native_mode(options: &Value) -> Result<&'static str, String> {
    if has_tool_rules(options.get("allowedTools")) {
        return Err(PER_TOOL_RULES.into());
    }
    match options.get("mode") {
        None | Some(Value::Null) => Err(MODE_REQUIRED.into()),
        Some(Value::String(s)) if s.is_empty() => Err(MODE_REQUIRED.into()),
        Some(Value::String(s)) if matches!(s.as_str(), "fullAuto" | "yolo") => Ok(YOLO),
        Some(other) => Err(format!(
            "Unsupported ZCode permission mode: {}",
            text(other)
        )),
    }
}

/// `Ok` when a mode change may proceed; otherwise the refusal message.
pub fn mode_guard(before: &Value, id: &str) -> Result<(), &'static str> {
    if session_id(before) != Some(id) {
        return Err(IDENTITY);
    }
    match before.pointer("/runtime/pendingRequestIds") {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Array(pending)) if pending.is_empty() => Ok(()),
        Some(_) => Err(PENDING),
    }
}

/// Session id as TS `sessionInfoFromPayload` reads it: a non-empty nested
/// `session` object wins over the root.
pub fn session_id(payload: &Value) -> Option<&str> {
    let nested = payload
        .get("session")
        .filter(|s| s.as_object().is_some_and(|o| !o.is_empty()));
    non_empty(nested.unwrap_or(payload).get("sessionId"))
}

pub fn native_permission_mode(snapshot: &Value) -> Option<&str> {
    non_empty(snapshot.pointer("/settings/permission/mode"))
}

/// Identity and mode readback that must both match before a mode is confirmed.
pub fn mode_confirmed(payload: &Value, id: &str, mode: &str) -> bool {
    session_id(payload) == Some(id) && native_permission_mode(payload) == Some(mode)
}

/// HarnessPermissionState for one session, or `None` when the snapshot names
/// another session or has no observed pending-request array. The edge supplies
/// `host` and `observed_at`.
pub fn permission_state(
    snapshot: &Value,
    id: &str,
    host: &str,
    observed_at: &str,
) -> Option<Value> {
    if session_id(snapshot) != Some(id) {
        return None;
    }
    let pending = snapshot
        .pointer("/projection/pendingPermissions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    // An explicit empty native array proves zero; an absent or malformed value does not.
    let ids = snapshot.pointer("/runtime/pendingRequestIds")?.as_array()?;
    let requests: Vec<Value> = ids
        .iter()
        .map(|raw| {
            let key = text(raw);
            let found = pending
                .iter()
                .find(|c| c.get("requestId").is_some_and(|r| text(r) == key));
            let mut request = json!({"id": key, "canRespond": true, "nativeMethod": NATIVE_METHOD});
            for field in ["turnId", "toolName", "command", "reason"] {
                if let Some(value) = found.and_then(|c| non_empty(c.get(field))) {
                    request[field] = json!(value);
                }
            }
            request
        })
        .collect();
    let mut state = json!({
        "target": {"hostId": host, "harness": NATIVE_HARNESS, "sessionId": id},
        "scope": "session",
        "supportedModes": [YOLO],
        "canSetMode": true,
        "pendingRequests": requests,
        "observedAt": observed_at,
    });
    if let Some(mode) = native_permission_mode(snapshot) {
        state["currentMode"] = json!(mode);
    }
    Some(state)
}

/// Reply for a respondPermission RPC. Any failure after send is unknown.
pub fn respond_reply(rpc: &Result<Value, ZcodeConnectionError>) -> Value {
    match rpc {
        Ok(_) => json!({"ok": true}),
        Err(error) => failure_reply(error),
    }
}

/// Refusal in the TS `{ok:false,error}` shape.
pub fn refusal(message: &str) -> Value {
    json!({"ok": false, "error": message})
}

/// Failure reply for a native call that was sent or refused before send.
pub fn failure_reply(err: &ZcodeConnectionError) -> Value {
    let message = match rpc_failure(err) {
        Failure::Rejected => REJECTED,
        Failure::NotAttempted { .. } => NOT_ATTEMPTED,
        Failure::Unknown(_) => UNKNOWN,
    };
    refusal(message)
}

/// Only an absent value, null or an empty string leaves per-tool rules unset.
/// Any other value (array, object, number, bool, non-empty text) is a rule.
fn has_tool_rules(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// Reply after a confirmed mode change, from the re-read that follows it. A
/// failed re-read is unknown: the native mode may already have changed.
pub fn readback_reply(after: Option<&Value>, id: &str, mode: &str) -> Value {
    match after {
        Some(snapshot) if mode_confirmed(snapshot, id, mode) => json!({"ok": true}),
        Some(_) => refusal(READBACK),
        None => refusal(UNKNOWN),
    }
}

/// Outer deadline for a method in the observer. `None` leaves mutations to
/// their own per-stage timeouts, so a sent write is never reported as BAD.
pub fn outer_deadline(method: &str) -> Option<Duration> {
    match method {
        "respondPermission" | "setPermissions" => None,
        _ => Some(READ_DEADLINE),
    }
}

/// Reply when the outer deadline fires: `null` for a permission read, or
/// `None` for the caller to report as an observer fault.
pub fn timeout_reply(method: &str) -> Option<Value> {
    match method {
        "getPermissionState" => Some(Value::Null),
        _ => None,
    }
}

/// Reply when the `setPermissions` budget runs out: the write may have landed.
pub fn budget_reply() -> Value {
    refusal(UNKNOWN)
}

fn non_empty(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// Native text for a JSON scalar, as TS `String(value)` renders it.
fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
