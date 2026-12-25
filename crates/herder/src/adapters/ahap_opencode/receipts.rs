use super::*;
/// Positive evidence comes from native message fields, never a synthesized
/// display ID or prompt text. Prefixes are the exact ZCode automation mapping;
/// they are compared to observed native anchors, not stripped from caller IDs.
pub(super) fn recovered_message_id(
    messages: &Value,
    session: &str,
    key: &str,
    harness: &str,
) -> Option<String> {
    if !valid_native_id(session) || !valid_native_id(key) {
        return None;
    }
    let mut accepted = vec![key.to_owned()];
    let mut automation_anchors = Vec::new();
    if harness == "zcode" {
        // The legacy writer's prefix mapping is not injective for caller keys
        // already in the native namespace. Such old requests stay UNKNOWN.
        if key.starts_with("agent-herder:auto:") || key.starts_with("queue_agent-herder:auto:") {
            return None;
        }
        let automation = format!("agent-herder:auto:{key}");
        automation_anchors.push(format!("queue_{automation}"));
        automation_anchors.push(automation);
        accepted.extend(automation_anchors.iter().cloned());
    }
    let rows = messages.as_array()?;
    if rows.len() > 200 {
        return None;
    }
    let correlated = |value: &Value| {
        value
            .as_str()
            .is_some_and(|id| accepted.iter().any(|expected| expected == id))
    };
    let candidates: Vec<_> = rows
        .iter()
        .filter(|row| {
            ["sourceCommandId", "inputId"]
                .iter()
                .any(|field| row.get(*field).is_some_and(&correlated))
        })
        .collect();
    if candidates.len() != 1 {
        return None;
    }
    let row = candidates[0];
    // OpenCode recovery must use the native record's session binding; the
    // requested SessionAddress cannot be substituted as positive evidence.
    if !(row.get("role").and_then(Value::as_str) == Some("user")
        || harness == "opencode" && is_opencode_synthetic_input(row, session))
        || (harness == "opencode" && row.get("sessionId").and_then(Value::as_str) != Some(session))
        || (harness != "opencode"
            && row
                .get("sessionId")
                .is_some_and(|id| id.as_str() != Some(session)))
        || harness == "zcode"
            && !row
                .get("sourceCommandId")
                .and_then(Value::as_str)
                .is_some_and(|id| automation_anchors.iter().any(|anchor| anchor == id))
        || ["sourceCommandId", "inputId"]
            .iter()
            .any(|field| row.get(*field).is_some_and(|value| !correlated(value)))
    {
        return None;
    }
    let native_id = row.get("nativeMessageId").and_then(Value::as_str)?;
    if !valid_native_id(native_id) || row.get("id").and_then(Value::as_str) != Some(native_id) {
        return None;
    }
    Some(native_id.to_owned())
}
// This is an internal opaque reference, never a native user-message ID.
// Encode both kinds so a native ID resembling this prefix is still unambiguous.
pub(super) const RECEIPT_PREFIX: &str = "ahap-receipt:v1:";
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "kind",
    content = "native_id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(super) enum ReceiptReference {
    Message(String),
    Turn(String),
}
impl ReceiptReference {
    pub(super) fn encode(&self) -> String {
        format!(
            "{RECEIPT_PREFIX}{}",
            serde_json::to_string(self).expect("string receipt")
        )
    }
    pub(super) fn decode(value: &str) -> Result<Self, ReadError> {
        let reference = if let Some(json) = value.strip_prefix(RECEIPT_PREFIX) {
            if json.len() > 32768 {
                return Err(ReadError("invalid receipt".into()));
            }
            serde_json::from_str(json)
                .map_err(|_| ReadError("invalid typed AHAP receipt".into()))?
        } else {
            // Receipts persisted by the earlier message-only port remain readable.
            Self::Message(value.into())
        };
        let (Self::Message(id) | Self::Turn(id)) = &reference;
        if !valid_native_id(id) {
            return Err(ReadError("invalid native receipt ID".into()));
        }
        Ok(reference)
    }
}
/// Admission proof belongs to this exact invocation. Optional legacy fields may
/// be absent for ordinary sends, never contradict the local target/key/harness.
pub(super) fn turn_failure(error: AhapError, target: &SessionAddress, key: &RequestKey, harness: &str, recovery: Option<&RecoveryInput>) -> SubmitError {
    let AhapError::TurnFailed { reason, data } = error else { return transport_failure(error); };
    let correlated = [("inputId",key.0.as_str()),("sessionId",target.native_session_id.as_str()),("harness",harness)]
        .iter().all(|(field,expected)| data.get(*field).map_or(recovery.is_none(), |value| value.as_str()==Some(*expected)));
    if !correlated {
        return SubmitError::OutcomeUnknown { receipt:None, reason:"native input receipt unavailable or invalid".into() };
    }
    let receipt = data["nativeInputMessageId"].as_str().filter(|id| valid_native_id(id)
        && recovery.is_none_or(|guard| *id != guard.input_item_id && *id != guard.turn_id))
        .map(|id| ReceiptReference::Message(id.into()).encode())
        .filter(|id| id.len() <= 4096)
        .map(|native_id| NativeReceipt {target:target.clone(),native_id});
    SubmitError::TurnFailed {receipt,reason}
}

pub(super) fn transport_failure(e: AhapError) -> SubmitError {
    match e {
        AhapError::BrowserSendUnconfirmed(diagnostic) => SubmitError::BrowserOutcomeUnknown(diagnostic),
        AhapError::ChatGptTabLimit(reason) => SubmitError::DefinitelyNotSent { reason },
        AhapError::NotSubmitted(reason) => SubmitError::DefinitelyNotSent { reason },
        AhapError::CodexInvalidCreateOptions => SubmitError::DefinitelyNotSent {
            reason: "invalid target directory or Codex settings".into(),
        },
        AhapError::CodexCreateQuotaNotSubmitted => SubmitError::DefinitelyNotSent {
            reason: "Codex quota guard rejected thread/start before native submission".into(),
        },
        AhapError::BeforeSend => SubmitError::DefinitelyNotSent { reason: "AHAP request was not written (deadline, queue or frame validation)".into() },
        AhapError::Unavailable => SubmitError::DefinitelyNotSent { reason: "AHAP runner unavailable before this request".into() },
        AhapError::Unsupported => SubmitError::DefinitelyNotSent { reason: "AHAP runner does not support this method".into() },
        AhapError::InvalidConfig => SubmitError::DefinitelyNotSent { reason: "AHAP runner configuration invalid".into() },
        _ => SubmitError::OutcomeUnknown {
            receipt: None,
            reason: "AHAP operation outcome unknown".into(),
        },
    }
}

#[test]
fn local_non_submission_errors_keep_distinct_reasons() {
    for (error, expected) in [
        (AhapError::BeforeSend, "not written"),
        (AhapError::Unavailable, "runner unavailable"),
        (AhapError::Unsupported, "does not support"),
        (AhapError::InvalidConfig, "configuration invalid"),
        (AhapError::NotSubmitted("AHAP runner restart failed before request: init handshake failed".into()), "init handshake failed"),
    ] {
        assert!(matches!(transport_failure(error), SubmitError::DefinitelyNotSent { reason } if reason.contains(expected)));
    }
    assert!(matches!(transport_failure(AhapError::OutcomeUnknown), SubmitError::OutcomeUnknown { .. }));
}
