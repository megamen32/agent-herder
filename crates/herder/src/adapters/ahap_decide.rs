//! Pure AHAP failure classification: no I/O, no process or clock access.

use crate::adapters::ahap_contract::may_retry;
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

/// A correlated mutation reported terminal failure *after* admitting the input.
/// This evidence is harness-independent and cannot be a pre-send refusal.
pub(super) fn admitted_turn_failed(method: &str, error: &Value) -> Option<super::AhapError> {
    let data = error.get("data")?.as_object()?;
    const KEYS: &[&str] = &["admitted","nonRetryable","reason","nativeInputMessageId","inputId","sessionId","harness"];
    let valid_id = |v: &Value| v.as_str().is_some_and(|id| !id.is_empty() && id.len() <= 4096 && !id.chars().any(char::is_control));
    if method != "sendMessage" || error["code"] != -32000
        || data.get("admitted").and_then(Value::as_bool) != Some(true)
        || data.get("nonRetryable").and_then(Value::as_bool) != Some(true)
        || !data.keys().all(|key| KEYS.contains(&key.as_str()))
        || ["nativeInputMessageId","inputId","sessionId","harness"].iter().any(|key| data.get(*key).is_some_and(|v| !valid_id(v)))
    { return None; }
    let reason: String = data.get("reason")?.as_str()?.chars().filter(|c| !c.is_control()).take(NOT_SUBMITTED_REASON_MAX).collect();
    if reason.trim().is_empty() { return None; }
    // Only bounded receipt/correlation fields survive, never the raw error body.
    let fields = ["nativeInputMessageId","inputId","sessionId","harness"].into_iter()
        .filter_map(|key| data.get(key).filter(|v| valid_id(v)).map(|v| (key.to_owned(), v.clone())))
        .collect();
    Some(super::AhapError::TurnFailed { reason, data: Value::Object(fields) })
}

/// After a lost runner only a read may start a new one: it submits nothing, so nothing can happen twice.
/// Which methods read is declared once, in the contract.
pub(super) fn should_restart(transport_closed: bool, timeout_reaped: bool, method: &str) -> bool {
    (transport_closed || timeout_reaped) && may_retry(method)
}

/// Longest runner reason carried to the caller; longer text is cut.
pub(super) const NOT_SUBMITTED_REASON_MAX: usize = 512;
const NOT_SUBMITTED_FALLBACK: &str = "AHAP reported the request not submitted";

/// Keys of the generic not-submitted proof. A key outside this set is an
/// extension that may contradict non-admission (for example a guard's own
/// fields), so such an error fails closed to unknown until it is reviewed.
/// `retryAfterMs` is the runner's own wait before a retry can be admitted; it must be a whole number.
const NOT_SUBMITTED_KEYS: [&str; 6] =
    ["outcome", "notSubmitted", "admitted", "retryable", "reason", "retryAfterMs"];

/// The runner's own proof, in `error.data`, that an RPC was admitted nowhere:
/// outcome, notSubmitted and admitted must match exactly, `retryable` must be
/// absent or false, and no key may lie outside `NOT_SUBMITTED_KEYS`. Any other
/// shape (missing data, admitted true, unknown outcome, extra keys) stays unknown.
/// The returned reason is caller-facing text: control characters are dropped
/// and it is bounded to `NOT_SUBMITTED_REASON_MAX` characters.
pub(super) fn not_submitted_reason(error: &Value) -> Option<String> {
    let data = error.get("data")?.as_object()?;
    let closed = data
        .keys()
        .all(|key| NOT_SUBMITTED_KEYS.contains(&key.as_str()));
    let proven = closed
        && data.get("outcome").and_then(Value::as_str) == Some("not_submitted")
        && data.get("notSubmitted").and_then(Value::as_bool) == Some(true)
        && data.get("admitted").and_then(Value::as_bool) == Some(false)
        && data
            .get("retryable")
            .is_none_or(|v| v.as_bool() == Some(false))
        && data.get("retryAfterMs").is_none_or(Value::is_u64);
    if !proven {
        return None;
    }
    let retry = data.get("retryAfterMs").and_then(Value::as_u64);
    let reason: String = data
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(NOT_SUBMITTED_REASON_MAX)
        .collect();
    let reason = if reason.trim().is_empty() {
        NOT_SUBMITTED_FALLBACK.to_owned()
    } else {
        reason
    };
    // The stable code stays first; the caller learns when a new attempt can go out.
    Some(match retry {
        Some(ms) => format!("{reason}; retry after {ms} ms"),
        None => reason,
    })
}

/// The adapter's own reason for a create it refused (`data.outcome:
/// not_created`): its error message, or `data.reason`, cleaned and bounded.
/// Only an error without any text gets the generic words.
pub(super) fn not_created_reason(method: &str, error: &Value) -> Option<String> {
    if method != "createSession" || error["data"]["outcome"] != "not_created" {
        return None;
    }
    let clean = |text: &str| -> String {
        text.chars().filter(|c| !c.is_control()).take(NOT_SUBMITTED_REASON_MAX).collect::<String>()
    };
    let reason = [&error["data"]["reason"], &error["message"]]
        .into_iter()
        .filter_map(Value::as_str)
        .map(clean)
        .find(|text| !text.trim().is_empty());
    Some(reason.unwrap_or_else(|| "Adapter confirmed no creation".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn error(data: Value) -> Value {
        json!({"code": -32000, "message": "refused", "data": data})
    }

    #[test]
    fn only_the_exact_not_submitted_proof_yields_a_reason() {
        let proof = |outcome: Value, not_submitted: Value, admitted: Value| {
            error(
                json!({"outcome": outcome, "notSubmitted": not_submitted, "admitted": admitted, "reason": "cwd not registered"}),
            )
        };
        let cases = [
            (
                proof(json!("not_submitted"), json!(true), json!(false)),
                Some("cwd not registered"),
            ),
            (
                proof(json!("not_submitted"), json!(true), json!(true)),
                None,
            ),
            (
                proof(json!("not_submitted"), json!(false), json!(false)),
                None,
            ),
            (
                proof(json!("not_submitted"), json!(true), json!("false")),
                None,
            ),
            (proof(json!("unknown"), json!(true), json!(false)), None),
            (
                proof(json!("not_submitted"), json!(null), json!(false)),
                None,
            ),
            (
                error(
                    json!({"outcome": "not_submitted", "notSubmitted": true, "admitted": false, "retryable": true}),
                ),
                None,
            ),
            (
                error(
                    json!({"outcome": "not_submitted", "notSubmitted": true, "admitted": false, "retryable": false}),
                ),
                Some(NOT_SUBMITTED_FALLBACK),
            ),
            (
                error(
                    json!({"outcome": "not_submitted", "notSubmitted": true, "admitted": false, "code": "codex_quota_guard"}),
                ),
                None,
            ),
            (
                error(
                    json!({"outcome": "not_submitted", "notSubmitted": true, "admitted": false, "reason": "deepseek_pace", "retryAfterMs": 3_432_071}),
                ),
                Some("deepseek_pace; retry after 3432071 ms"),
            ),
            (
                error(
                    json!({"outcome": "not_submitted", "notSubmitted": true, "admitted": false, "reason": "deepseek_pace", "retryAfterMs": "soon"}),
                ),
                None,
            ),
            (error(json!("not_submitted")), None),
            (json!({"code": -32000, "message": "refused"}), None),
            (
                json!({"code": -32000, "message": "refused", "data": null}),
                None,
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(not_submitted_reason(&input).as_deref(), expected, "{input}");
        }
    }

    #[test]
    fn a_proof_without_usable_reason_gets_the_fixed_fallback() {
        let fallback = Some(NOT_SUBMITTED_FALLBACK);
        for data in [
            json!({"outcome": "not_submitted", "notSubmitted": true, "admitted": false}),
            json!({"outcome": "not_submitted", "notSubmitted": true, "admitted": false, "reason": 7}),
            json!({"outcome": "not_submitted", "notSubmitted": true, "admitted": false, "reason": "  \n\t "}),
        ] {
            assert_eq!(
                not_submitted_reason(&error(data.clone())).as_deref(),
                fallback,
                "{data}"
            );
        }
    }

    #[test]
    fn reason_loses_control_characters_and_is_bounded() {
        let proof = |reason: &str| {
            error(
                json!({"outcome": "not_submitted", "notSubmitted": true, "admitted": false, "reason": reason}),
            )
        };
        assert_eq!(
            not_submitted_reason(&proof("a\nb\u{0007}c\u{1b}[0m")).as_deref(),
            Some("abc[0m")
        );
        let long: String = "я".repeat(NOT_SUBMITTED_REASON_MAX + 40);
        let bounded = not_submitted_reason(&proof(&long)).unwrap();
        assert_eq!(bounded.chars().count(), NOT_SUBMITTED_REASON_MAX);
        assert!(bounded.chars().all(|c| c == 'я'));
    }
}

#[test]
fn admitted_failed_turn_requires_exact_nonretryable_proof_and_send_method() {
    use serde_json::json;
    let base=json!({"code":-32000,"message":"synthetic","data":{"reason":"exact synthetic reason","admitted":true,"nonRetryable":true}});
    assert!(matches!(admitted_turn_failed("sendMessage",&base),Some(super::AhapError::TurnFailed{reason,..}) if reason=="exact synthetic reason"));
    assert!(admitted_turn_failed("createSession",&base).is_none());
    for (field,val) in [("admitted",json!(false)),("nonRetryable",json!(false)),("reason",json!("")),("notSubmitted",json!(true)),("admissionUnknown",json!(true)),("inputId",json!(null))] {
        let mut bad=base.clone();bad["data"][field]=val;
        assert!(admitted_turn_failed("sendMessage",&bad).is_none(),"{field}");
    }
    let mut missing=base.clone();missing["data"].as_object_mut().unwrap().remove("nonRetryable");
    assert!(admitted_turn_failed("sendMessage",&missing).is_none());
}

#[test]
fn supplied_invalid_terminal_receipt_never_proves_admission() {
    use serde_json::json;
    let base=json!({"code":-32000,"message":"synthetic","data":{"reason":"fixture failure","admitted":true,"nonRetryable":true}});
    assert!(admitted_turn_failed("sendMessage",&base).is_some());
    for bad in [Value::Null,json!(""),json!(17),json!("invalid\n"),json!("x".repeat(4097))] {
        let mut reply=base.clone();reply["data"]["nativeInputMessageId"]=bad;
        assert!(admitted_turn_failed("sendMessage",&reply).is_none(),"present invalid receipt: {reply}");
    }
}

#[test]
fn a_refused_create_keeps_the_adapter_reason() {
    use serde_json::json;
    let refused = |message: &str, data: Value| json!({"code": -32000, "message": message, "data": data});
    for (method, error, expected) in [
        ("createSession", refused("claude.ai refused: trusted device required", json!({"outcome":"not_created"})),
            Some("claude.ai refused: trusted device required")),
        ("createSession", refused("generic", json!({"outcome":"not_created","reason":"repository not connected"})),
            Some("repository not connected")),
        ("createSession", refused("", json!({"outcome":"not_created"})), Some("Adapter confirmed no creation")),
        ("createSession", refused("bad\u{7}\nline", json!({"outcome":"not_created"})), Some("badline")),
        ("createSession", refused("x", json!({"outcome":"unknown"})), None),
        ("sendMessage", refused("x", json!({"outcome":"not_created"})), None),
    ] {
        assert_eq!(not_created_reason(method, &error).as_deref(), expected, "{error}");
    }
}
