//! Pure AHAP failure classification: no I/O, no process or clock access.

use super::read_failure::safe_read;
use crate::domain::adapter::BrowserSendDiagnostic;
use crate::error::browser_send_diagnostic;
use serde_json::Value;

pub(super) fn codex_create_quota_not_submitted(harness: &str, method: &str, error: &Value) -> bool {
    // The method/harness are local call context, never selected by error.data.
    if harness != "codex" || !matches!(method, "createSession" | "createSessionWithOptions") {
        return false;
    }
    let Some(error) = error.as_object() else {
        return false;
    };
    let Some(data) = error.get("data").and_then(Value::as_object) else {
        return false;
    };
    // Unknown extensions may contradict non-admission: fail closed until reviewed.
    error.len() == 3
        && error.get("code").and_then(Value::as_i64) == Some(-32000)
        && error.get("message").and_then(Value::as_str).is_some()
        && data.len() == 8
        && data.get("outcome").and_then(Value::as_str) == Some("not_submitted")
        && data.get("admitted").and_then(Value::as_bool) == Some(false)
        && data.get("notSubmitted").and_then(Value::as_bool) == Some(true)
        && data.get("retryable").and_then(Value::as_bool) == Some(false)
        && data.get("code").and_then(Value::as_str) == Some("codex_quota_guard")
        && data.get("method").and_then(Value::as_str) == Some(method)
        && data.get("operation").and_then(Value::as_str) == Some("thread/start")
        && matches!(
            data.get("reason").and_then(Value::as_str),
            Some(
                "provider_denied"
                    | "below_reserve"
                    | "quota_unknown"
                    | "quota_snapshot_expired"
                    | "quota_policy_unavailable"
            )
        )
}

pub(super) fn browser_send_unconfirmed(
    harness: &str,
    method: &str,
    error: &Value,
) -> Option<BrowserSendDiagnostic> {
    if method != "sendMessage" || error["code"].as_i64() != Some(-32000) {
        return None;
    }
    let data = error.get("data")?;
    if data["method"] != "sendMessage" || data["outcome"] != "unknown" || data["retryable"] != false
    {
        return None;
    }
    browser_send_diagnostic(data).filter(|d| d.belongs_to(harness))
}

pub(super) fn should_restart(transport_closed: bool, timeout_reaped: bool, method: &str) -> bool {
    (transport_closed || timeout_reaped) && safe_read(method)
}
