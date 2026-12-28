use super::*;

pub(crate) fn recovery_id(sid: &str, key: &str) -> Option<String> {
    let suffix = key
        .strip_prefix(KEY_PREFIX)
        .or_else(|| key.strip_prefix(WAIT_WAKE_PREFIX)).or_else(|| key.strip_prefix(crate::domain::auto_continue::KEY))
        .or_else(|| key.strip_prefix(CANONICAL_RESUME_PREFIX))?;
    if key.len() > MAX_REQUEST_KEY_BYTES || suffix.trim().is_empty() {
        return None;
    }
    let encoded = serde_json::to_vec(&["herder-opencode-synthetic-queue-v1", sid, key]).ok()?;
    let digest: String = Sha256::digest(encoded)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(format!("{ID_PREFIX}{digest}"))
}

pub(super) fn valid_recovery_id(id: &str) -> bool {
    id.strip_prefix(ID_PREFIX).is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    })
}

pub(super) fn scoped_metadata(metadata: &Value, sid: &str, id: &str, key: &str) -> bool {
    metadata["agentHerderInputId"].as_str() == Some(key)
        && metadata["agentHerderSessionId"].as_str() == Some(sid)
        && metadata["agentHerderContinuation"] == CONTINUATION
        && recovery_id(sid, key).as_deref() == Some(id)
}

pub(super) fn inbox_matches(row: &Value, sid: &str, id: &str, key: &str, message: Option<&str>) -> bool {
    row["id"].as_str() == Some(id)
        && row["sessionID"].as_str() == Some(sid)
        && row["type"] == "synthetic"
        && row["delivery"] == "queue"
        && valid_frame_time(row).is_some()
        && row["payload"]["description"] == DESCRIPTION
        && row["payload"]["text"]
            .as_str()
            .is_some_and(|text| !text.is_empty() && message.is_none_or(|expected| text == expected))
        && scoped_metadata(&row["payload"]["metadata"], sid, id, key)
}

pub(super) fn quota_still_available(permit: &RecoveryPermit<'_>) -> bool {
    permit
        .quota_proof
        .as_ref()
        .is_none_or(|proof| (proof.still_available)())
}

pub(super) fn native_receipt(target: &SessionAddress, id: String) -> NativeReceipt {
    NativeReceipt {
        target: target.clone(),
        native_id: id,
    }
}

pub(super) fn session_path(sid: &str) -> String {
    format!("/api/session/{sid}")
}

pub(super) fn read_unavailable() -> ReadError {
    ReadError("OpenCode recovery read is unavailable or has an unexpected schema".into())
}

pub(super) fn read_refusal(error: ReadError) -> SubmitError {
    definitely_not_sent(&error.0)
}
