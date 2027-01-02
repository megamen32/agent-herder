//! Safe, structured diagnostics. Constructors never retain arbitrary request values.
use crate::domain::adapter::{BrowserSendDiagnostic, SendMode};
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    None,
    Confirmed,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Retry {
    /// The identical rejected request may be retried with its original key.
    /// A changed payload needs a new key if the original intent was recorded.
    SafeSameKey,
    ReadReceipt,
    Forbidden,
}

/// A suggested field value, never an instruction to modify or replay a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fix {
    pub mode: &'static str,
}

/// Values are constructed from known literals, never from user-supplied strings.
/// Receipt and diagnostic references must be server-issued opaque, non-secret IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub code: &'static str,
    pub field: Option<&'static str>,
    pub received: Option<&'static str>,
    pub expected: Option<Vec<&'static str>>,
    pub fix: Option<Fix>,
    pub effect: Effect,
    pub retry: Retry,
    pub receipt_ref: Option<String>,
    pub diagnostic_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A recovered FastAgent generation could not start a replacement process.
pub(crate) const FAST_AGENT_RESTART_UNAVAILABLE: &str =
    "FastAgent was interrupted and could not restart the worker";
/// A terminal diagnostic still present in rows written by older runners.
pub(crate) const FAST_AGENT_LEGACY_INTERRUPTION: &str =
    "Interrupted before FastAgent confirmed a native session; task was not replayed";

/// Explicit admission and terminal turn failure; this is never a before-send refusal.
pub(crate) fn admitted_turn_failure(body: &Value) -> bool {
    body["code"] == "native_turn_failed" && body["outcome"] == "turn_failed"
        && body["admitted"] == true && body["nonRetryable"] == true
        && body["effect"] == "confirmed" && body["retry"] == "forbidden"
        && body["reason"].as_str().is_some_and(|reason| !reason.is_empty())
}

fn mode_name(mode: SendMode) -> &'static str {
    match mode {
        SendMode::Current => "current",
        SendMode::Queue => "queue",
        SendMode::Start => "start",
    }
}

/// The reason of a stored refusal. A projection (`structuredContent`) only ever held a cleaned reason or a known
/// code. A raw record written before cleaning existed may hold the message, so it shows known codes only.
pub(crate) fn recovered_delivery_reason(value: &serde_json::Value) -> Option<String> {
    let (record, cleaned) = match value.get("structuredContent") {
        Some(projection) => (projection, true),
        None => (value, value["reason_sanitized"] == true),
    };
    let reason = record.get("reason")?.as_str()?;
    if cleaned { delivery_refusal_reason(reason, "") } else { safe_refusal_reason(reason).map(str::to_owned) }
}

#[cfg(test)]
#[test]
fn recovered_delivery_reason_rejects_legacy_prompt_echoes() {
    use serde_json::json;
    assert_eq!(recovered_delivery_reason(&json!({"reason":"private\nmessage"})), None);
    for value in [json!({"reason":"fixture hidden","reason_sanitized":true}), json!({"structuredContent":{"reason":"fixture hidden"}})] {
        assert_eq!(recovered_delivery_reason(&value).as_deref(), Some("fixture hidden"));
    }
    assert_eq!(recovered_delivery_reason(&json!({"reason":"browser_before_send"})).as_deref(), Some("browser_before_send"));
}

/// How much of an adapter's refusal text is looked at to make the caller-facing one.
const REASON_READ_MAX: usize = 2_000;
/// Fewest characters at the end of a reason that count as the start of a message the adapter cut off.
const CUT_ECHO_MIN: usize = 12;

/// The caller-facing text of a refusal: one short line without the echoed prompt, credentials, URL queries and
/// local paths. An adapter's text is not trusted: that it proves nothing was sent does not make its wording safe.
pub(crate) fn delivery_refusal_reason(reason: &str, message: &str) -> Option<String> {
    if let Some(code) = safe_refusal_reason(reason) {
        return Some(code.to_owned());
    }
    let shown: String = without_echo(reason, message)
        .chars()
        .map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c })
        .collect();
    // First the one that knows a labelled value may take several words: the other cuts the label off its value.
    let shown = crate::workflows::autopilot::failure_text::sanitize(&shown);
    let shown = crate::application::scoped_stop::session_autopilot::judge::redact(&shown);
    (!shown.is_empty()).then_some(shown)
}

/// `reason` with every echo of `message` replaced. Spaces and control characters are not compared, because an
/// adapter may have dropped them; an echo cut off by the end of the reason counts too.
fn without_echo(reason: &str, message: &str) -> String {
    let compared = |c: &char| !c.is_control() && !c.is_whitespace();
    let reason: Vec<char> = reason.chars().take(REASON_READ_MAX).collect();
    let message: Vec<char> = message.chars().filter(compared).take(REASON_READ_MAX).collect();
    let echo_end = |start: usize| {
        let rest = reason[start..].iter().enumerate().filter(|(_, c)| compared(c));
        let (mut same, mut end) = (0, start);
        for ((at, c), expected) in rest.zip(&message) {
            if c != expected {
                return None;
            }
            (same, end) = (same + 1, start + at + 1);
        }
        (same > 0 && (same == message.len() || same >= CUT_ECHO_MIN)).then_some(end)
    };
    let (mut out, mut at) = (String::new(), 0);
    while at < reason.len() {
        match compared(&reason[at]).then(|| echo_end(at)).flatten() {
            Some(end) => {
                out.push_str("[redacted]");
                at = end;
            }
            None => {
                out.push(reason[at]);
                at += 1;
            }
        }
    }
    out
}

#[cfg(test)]
#[test]
fn delivery_refusal_reason_is_bounded_and_redacted() {
    assert_eq!(delivery_refusal_reason("browser_before_send", "prompt").as_deref(), Some("browser_before_send"));
    assert_eq!(delivery_refusal_reason("bad\nprivate prompt", "private prompt").as_deref(), Some("bad [redacted]"));
    assert_eq!(delivery_refusal_reason(&"я".repeat(201), "prompt").unwrap().chars().count(), 161);
    assert_eq!(delivery_refusal_reason(" ", "prompt"), None);
    // Our own pause before the press: the stable code and the wait reach the caller unchanged.
    assert_eq!(delivery_refusal_reason("deepseek_pace; retry after 3432071 ms", "Сверх лимита.").as_deref(),
        Some("deepseek_pace; retry after 3432071 ms"));
    // The AHAP client drops control characters from a reason and cuts it before it gets here.
    let long = "line one\nline two\tand more words ".repeat(40);
    let echoed: String = format!("model refused: {long}").chars().filter(|c| !c.is_control()).take(512).collect();
    let cases = [
        ("bad privatemessage end", "private\nmessage", "bad [redacted] end"),
        ("bad private message", "private\r\nmessage", "bad [redacted]"),
        (echoed.as_str(), long.as_str(), "model refused: [redacted]"),
        ("a queue is full", "a queue is a list of waiting jobs", "a queue is full"),
        ("no text", " \n", "no text"),
        ("credential=fixture-secret; cwd=/home/fixture/private", "hello", "credential=<redacted> <path>"),
        ("login failed for sk-fixture1234567890 at https://u:p@host/x?token=abc", "hello", "login failed for [REDACTED] at https://host/x"),
        ("model glm-9 is not available", "hello", "model glm-9 is not available"),
        ("Authorization: Basic Zml4dHVyZTpmaXh0dXJl", "hello", "[REDACTED]"),
        ("denied Authorization=Digest username=u, response=Zml4dHVy", "hello", "denied [REDACTED]"),
        ("denied: Bearer Zml4dHVyZTpmaXh0dXJl", "hello", "denied: [REDACTED]"),
        ("failed at C:\\Users\\fixture\\private.json", "hello", "failed at <path>"),
        ("open (/home/fixture/private.json).", "hello", "open <path>"),
    ];
    for (reason, message, expected) in cases {
        let shown = delivery_refusal_reason(reason, message);
        assert_eq!(shown.as_deref(), Some(expected), "{message:?}");
        assert_eq!(delivery_refusal_reason(expected, ""), shown, "a stored reason is read back unchanged");
    }
}

/// Pure: the field a refused send names and what its sender does next.
pub(crate) fn refusal_advice(reason: Option<&str>) -> (Option<&'static str>, &'static str) {
    match reason {
        Some("message_too_long") => (Some("message"), "a shorter message, or the long part as an attached file; the same text is refused again"),
        _ => (None, "check the configured adapter and request before using a new request key"),
    }
}

pub(crate) fn safe_refusal_reason(reason: &str) -> Option<&'static str> {
    match reason {
        "native adapter reports no admission" | "native_not_submitted" => Some("native_not_submitted"),
        "browser_before_send" => Some("browser_before_send"),
        "message_too_long" => Some("message_too_long"),
        "browser_scope_check_failed" => Some("browser_scope_check_failed"),
        "browser_page_unavailable" => Some("browser_page_unavailable"),
        "browser_tab_capacity" => Some("browser_tab_capacity"),
        "browser_tab_identity" => Some("browser_tab_identity"),
        "browser_site_refused" => Some("browser_site_refused"),
        "chatgpt_composer_preflight" => Some("chatgpt_composer_preflight"),
        "chatgpt_editor_unavailable" => Some("chatgpt_editor_unavailable"),
        "chatgpt_draft_present" => Some("chatgpt_draft_present"),
        "chatgpt_draft_foreign" => Some("chatgpt_draft_foreign"),
        "chatgpt_draft_foreign_attachments" => Some("chatgpt_draft_foreign_attachments"),
        "chatgpt_foreign_draft_save_failed" => Some("chatgpt_foreign_draft_save_failed"),
        "chatgpt_foreign_draft_cancelled" => Some("chatgpt_foreign_draft_cancelled"),
        "chatgpt_foreign_draft_confirmation_pending" => Some("chatgpt_foreign_draft_confirmation_pending"),
        "chatgpt_foreign_draft_confirmation_unavailable" => Some("chatgpt_foreign_draft_confirmation_unavailable"),
        "chatgpt_attachments_pending" => Some("chatgpt_attachments_pending"),
        "chatgpt_dot_attachment_requires_text" => Some("chatgpt_dot_attachment_requires_text"),
        "chatgpt_dot_task_attachments_unsupported" => Some("chatgpt_dot_task_attachments_unsupported"),
        "chatgpt_attempt_pending" => Some("chatgpt_attempt_pending"),
        "chatgpt_mode_unavailable" => Some("chatgpt_mode_unavailable"),
        "chatgpt_recovery_changed" => Some("chatgpt_recovery_changed"),
        "chatgpt_context_changed" => Some("chatgpt_context_changed"),
        "chatgpt_baseline_unavailable" => Some("chatgpt_baseline_unavailable"),
        "chatgpt_fill_refused" => Some("chatgpt_fill_refused"),
        "chatgpt_click_refused" => Some("chatgpt_click_refused"),
        "unsupported_harness" => Some("unsupported_harness"),
        "unsupported_transport" => Some("unsupported_transport"),
        "missing_init" => Some("missing_init"),
        "missing_send_message" => Some("missing_send_message"),
        "missing_get_session" => Some("missing_get_session"),
        "missing_get_session_messages" => Some("missing_get_session_messages"),
        "attachments_not_advertised" => Some("attachments_not_advertised"),
        "adapter_does_not_support_attachments" => Some("adapter_does_not_support_attachments"),
        "attachment_caption_required" => Some("attachment_caption_required"),
        "turn_settings_unsupported" => Some("turn_settings_unsupported"),
        "attachment_check_refused" => Some("attachment_check_refused"),
        "mutation_not_ready" => Some("mutation_not_ready"),
        "target_mismatch" => Some("target_mismatch"),
        "empty_payload" => Some("empty_payload"),
        "invalid_request_key" => Some("invalid_request_key"),
        _ => None,
    }
}

#[cfg(test)]
mod refusal_reason_tests {
    use super::*;

    #[test]
    fn browser_refusal_survives_receipt_projection() {
        for (raw, expected) in [
            ("native adapter reports no admission", Some("native_not_submitted")),
            ("browser_before_send", Some("browser_before_send")),
            ("message_too_long", Some("message_too_long")),
            ("browser_tab_capacity", Some("browser_tab_capacity")),
            ("browser_tab_identity", Some("browser_tab_identity")),
            ("browser_site_refused", Some("browser_site_refused")),
            ("chatgpt_composer_preflight", Some("chatgpt_composer_preflight")),
            ("chatgpt_composer_preflight: private text", None),
        ] {
            assert_eq!(safe_refusal_reason(raw), expected);
        }
    }

    #[test]
    fn a_refusal_for_length_tells_the_sender_to_shorten_the_message() {
        let (field, expected) = refusal_advice(Some("message_too_long"));
        assert_eq!((field, expected.contains("shorter")), (Some("message"), true));
        for other in [Some("browser_before_send"), None] {
            assert_eq!(refusal_advice(other).0, None);
        }
    }

    #[test]
    fn refusal_diagnostics_only_expose_known_rules() {
        for reason in [
            "unsupported_harness",
            "unsupported_transport",
            "missing_init",
            "missing_send_message",
            "missing_get_session",
            "missing_get_session_messages",
            "attachments_not_advertised",
            "adapter_does_not_support_attachments",
            "attachment_caption_required",
            "turn_settings_unsupported",
            "attachment_check_refused",
            "mutation_not_ready",
            "target_mismatch",
            "empty_payload",
            "invalid_request_key",
        ] {
            assert_eq!(safe_refusal_reason(reason), Some(reason));
            let receipt = serde_json::json!(Diagnostic::attachments_unsupported(
                safe_refusal_reason(reason).unwrap()
            ));
            assert_eq!(receipt["reason"], reason);
            assert_eq!(receipt["effect"], "none");
        }
        assert_eq!(safe_refusal_reason("sensitive user data"), None);
    }
}

impl Diagnostic {
    pub(crate) fn invalid_attachments(reason: &'static str) -> Self {
        Self {
            code: "invalid_attachments",
            reason: Some(reason.into()),
            field: Some("attachments"),
            received: Some(reason),
            expected: None,
            fix: None,
            effect: Effect::None,
            retry: Retry::SafeSameKey,
            receipt_ref: None,
            diagnostic_ref: None,
        }
    }

    pub(crate) fn attachments_unsupported(reason: &'static str) -> Self {
        Self {
            code: "attachments_unsupported",
            reason: Some(reason.into()),
            field: Some("attachments"),
            received: None,
            expected: Some(vec!["a native browser adapter with attachment support"]),
            fix: None,
            effect: Effect::None,
            retry: Retry::SafeSameKey,
            receipt_ref: None,
            diagnostic_ref: None,
        }
    }

    /// Call only after the requested mode is proven unsupported, before dispatch.
    /// A suggestion requires one distinct supported alternative; it is conditional
    /// on the caller wanting that behavior and is never applied automatically.
    pub fn wrong_mode(received: SendMode, supported: &[SendMode]) -> Self {
        let mut expected = Vec::new();
        for &mode in supported {
            let name = mode_name(mode);
            if !expected.contains(&name) {
                expected.push(name);
            }
        }
        let fix = match expected.as_slice() {
            [only] if *only != mode_name(received) => Some(Fix { mode: only }),
            _ => None,
        };
        Self {
            code: "unsupported_mode",
            reason: None,
            field: Some("mode"),
            received: Some(mode_name(received)),
            expected: Some(expected),
            fix,
            effect: Effect::None,
            retry: Retry::SafeSameKey,
            receipt_ref: None,
            diagnostic_ref: None,
        }
    }

    /// Explicit target and reply target disagree. Neither value is safe to echo;
    /// only the caller can decide which target was intended.
    pub fn reply_to_conflict(_target: &str, _reply_to: &str) -> Self {
        Self {
            code: "reply_to_conflict",
            reason: None,
            field: Some("reply_to"),
            received: Some("[REDACTED]"),
            expected: Some(vec![
                "reply_to and explicit target must identify the same session",
            ]),
            fix: None,
            effect: Effect::None,
            retry: Retry::SafeSameKey,
            receipt_ref: None,
            diagnostic_ref: None,
        }
    }

    /// The canonical instance gate is held by another operation. Nothing was
    /// submitted, so the same request key may be retried once the gate frees.
    pub fn scope_busy() -> Self {
        Self {
            code: "scope_busy",
            reason: None,
            field: None,
            received: None,
            expected: Some(vec!["the canonical instance gate to be released"]),
            fix: None,
            effect: Effect::None,
            retry: Retry::SafeSameKey,
            receipt_ref: None,
            diagnostic_ref: None,
        }
    }

    /// A create whose native outcome is unknown. The identical request with the
    /// same request key recovers the created session instead of making a
    /// second one, so the safe next action is a same-key repeat.
    pub fn create_unknown(receipt_ref: Option<String>) -> Self {
        Self {
            code: "create_outcome_unknown",
            reason: None,
            field: None,
            received: None,
            expected: Some(vec!["the same request to recover the created session"]),
            fix: None,
            effect: Effect::Unknown,
            retry: Retry::SafeSameKey,
            receipt_ref: receipt_ref.filter(|r| !r.is_empty()),
            diagnostic_ref: None,
        }
    }

    /// An unknown outcome must never be resubmitted; reconcile a known receipt.
    pub fn outcome_unknown(receipt_ref: Option<String>) -> Self {
        let retry = if receipt_ref.as_deref().is_some_and(|r| !r.is_empty()) {
            Retry::ReadReceipt
        } else {
            Retry::Forbidden
        };
        Self {
            code: "outcome_unknown",
            reason: None,
            field: None,
            received: None,
            expected: None,
            fix: None,
            effect: Effect::Unknown,
            retry,
            receipt_ref: receipt_ref.filter(|r| !r.is_empty()),
            diagnostic_ref: None,
        }
    }

    pub(crate) fn browser_send_unknown(diagnostic: Option<BrowserSendDiagnostic>) -> Value {
        let mut value = serde_json::json!(Self::outcome_unknown(None));
        if let Some(diagnostic) = diagnostic {
            value["browser_diagnostic"] = serde_json::json!(diagnostic);
        }
        value
    }
}

pub(crate) fn browser_send_diagnostic(value: &Value) -> Option<BrowserSendDiagnostic> {
    BrowserSendDiagnostic::from_pair(
        value.get("stage")?.as_str()?,
        value.get("reason")?.as_str()?,
    )
}

pub(crate) fn stored_browser_send_diagnostic(
    raw: Option<&str>,
    projected: bool,
) -> Option<BrowserSendDiagnostic> {
    let data: Value = serde_json::from_str(raw?).ok()?;
    let body = if projected {
        data.get("structuredContent")?
    } else {
        &data
    };
    browser_send_diagnostic(body.get("browser_diagnostic")?)
}

/// Validate resolved identities before any intent or native submission. Resolution
/// itself belongs to the caller; missing identities must not be treated as equal.
pub fn validate_reply_target(target: &str, reply_target: &str) -> Result<(), Diagnostic> {
    if target.is_empty() || reply_target.is_empty() || target != reply_target {
        return Err(Diagnostic::reply_to_conflict(target, reply_target));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::adapter::SendMode;

    #[test]
    fn wrong_mode_is_rejected_and_only_one_supported_mode_is_suggested() {
        let err = Diagnostic::wrong_mode(SendMode::Current, &[SendMode::Start]);
        let value = serde_json::to_value(&err).unwrap();
        assert_eq!(value["field"], "mode");
        assert_eq!(value["received"], "current");
        assert_eq!(value["effect"], "none");
        assert_eq!(value["retry"], "safe_same_key");
        assert_eq!(value["fix"]["mode"], "start");
        assert!(
            Diagnostic::wrong_mode(SendMode::Current, &[SendMode::Start, SendMode::Queue])
                .fix
                .is_none()
        );
        assert!(Diagnostic::wrong_mode(SendMode::Current, &[]).fix.is_none());
    }

    #[test]
    fn unsupported_mode_never_reaches_submit() {
        use crate::domain::adapter::{
            DecisionError, SendCommand, SessionActivity, SessionSnapshot, decide_send,
        };
        use crate::domain::address::{
            Authorization, Availability, Capability, CapabilityVersion, InstanceRef, NodeRef,
            SessionAddress, Support,
        };
        let snapshot = SessionSnapshot {
            address: SessionAddress {
                instance: InstanceRef {
                    node: NodeRef("node".into()),
                    instance_id: "instance".into(),
                },
                native_session_id: "session".into(),
            },
            human_stop: false,
            activity: SessionActivity::Idle,
            capabilities: vec![Capability {
                name: "deliver.current".into(),
                version: CapabilityVersion {
                    adapter_version: "1".into(),
                    capability_version: "1".into(),
                },
                supported: Support::Unsupported,
                available: Availability::Available,
                authorized: Authorization::Authorized,
            }],
        };
        let mut effects = 0;
        let result = decide_send(
            &snapshot,
            &SendCommand {
                mode: SendMode::Current,
            },
        )
        .map(|_| effects += 1)
        .map_err(|err| match err {
            DecisionError::UnsupportedMode(mode) => {
                Diagnostic::wrong_mode(mode, &[SendMode::Start])
            }
            other => panic!("unexpected decision: {other:?}"),
        });
        assert_eq!(effects, 0);
        assert_eq!(result.unwrap_err().effect, Effect::None);
    }

    #[test]
    fn reply_conflict_does_not_choose_a_target_or_expose_values() {
        let mut effects = 0;
        let result = validate_reply_target("secret-session", "secret-reply").map(|()| effects += 1);
        let err = result.unwrap_err();
        assert_eq!(effects, 0);
        assert!(validate_reply_target("", "").is_err());
        assert!(validate_reply_target("same", "same").is_ok());
        let value = serde_json::to_value(&err).unwrap();
        assert_eq!(value["field"], "reply_to");
        assert_eq!(value["effect"], "none");
        assert_eq!(value["retry"], "safe_same_key");
        assert!(value["fix"].is_null());
        assert!(!value.to_string().contains("secret-"));
        assert!(!format!("{err:?}").contains("secret-"));
    }

    #[test]
    fn unknown_outcome_requires_receipt_read_and_never_retries() {
        let err = Diagnostic::outcome_unknown(Some("receipt-1".into()));
        let value = serde_json::to_value(err).unwrap();
        assert_eq!(value["effect"], "unknown");
        assert_eq!(value["retry"], "read_receipt");
        assert_eq!(value["receipt_ref"], "receipt-1");
        let no_receipt = serde_json::to_value(Diagnostic::outcome_unknown(None)).unwrap();
        assert_eq!(no_receipt["retry"], "forbidden");
    }
}
