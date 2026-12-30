use super::*;

pub(super) fn cloud_callback(record: &Record) -> bool {
    record.item.parent.0.starts_with("claude-web:")
}

/// A durable cloud dispatch whose receipt is ambiguous must never be sent
/// again. The legacy `None` state still needs the store-time compatibility
/// check in `acquire_lease`; this pure predicate is the safe fast path shared
/// by discovery and leasing.
pub(super) fn must_refuse_unsettled_cloud(record: &Record) -> bool {
    cloud_callback(record) && record.cloud_dispatch_unsettled == Some(true)
}

pub(super) fn completed_outcome(receipt: Option<&str>) -> &'static str {
    match receipt {
        Some(code) if crate::application::claude_web_parent::session_refused(code) => "failed",
        _ => "delivered",
    }
}

pub(super) fn callback_state(
    finished: bool,
    unsettled: bool,
    sending: bool,
    receipt: Option<&str>,
) -> &'static str {
    if finished {
        if receipt == Some(expiry::EXPIRED) {
            return expiry::EXPIRED;
        }
        if completed_outcome(receipt) == "failed"
            || matches!(receipt, Some("unsupported" | "closed"))
        {
            "failed"
        } else {
            "acked"
        }
    } else if sending {
        "sent"
    } else if unsettled {
        "unknown"
    } else {
        "queued"
    }
}

pub(super) fn release_decision(cloud: bool, error: &ParentSinkError) -> (bool, &'static str) {
    if error.code == PARENT_BUSY {
        return (false, "retrying");
    }
    (
        cloud
            && error.retry_at.is_none()
            && error.code != "cloud_sender_unreachable"
            && error.code != crate::application::claude_web_parent::CLOUD_MESSAGE_NOT_ACCEPTED,
        if error.retry_at.is_some() {
            "retrying"
        } else {
            "failed"
        },
    )
}

/// A sibling can be deferred only if it is still due and no live or ambiguous
/// lease must be reconciled. Its recorded attempts remain authoritative.
pub(super) fn can_defer_busy(record: &Record, parent: &SessionRef, now: u64) -> bool {
    !record.finished
        && &record.item.parent == parent
        && now >= record.ready_at
        && record.cloud_dispatch_unsettled != Some(true)
        && !record.attempt_log.last().is_some_and(|attempt| attempt.finished_at.is_none())
}

pub(super) fn needs_overdue_notice(record: &Record, now: u64, timeout: u64) -> bool {
    let last = record.attempt_log.last();
    let only_busy = record.parent_busy
        && last.is_none_or(|attempt| attempt.error.as_deref() == Some(PARENT_BUSY));
    let failed = record.receipt.as_ref().is_some_and(|receipt| receipt["outcome"] == "unsupported");
    let created = record.created_at.or_else(|| record.attempt_log.first().map(|attempt| attempt.started_at));
    !only_busy
        && !(expiry::old(record, now)
            && (record.bundle_key.is_some() || super::bundle::eligible(record, true)))
        && !record.bundle_missing
        && (!record.finished || failed)
        && record.item.payload["kind"] != "callback_delivery_failure"
        && created.is_some_and(|created| now.saturating_sub(created) >= timeout)
}

/// The key one try is sent under. A lost answer keeps the key, so nothing is
/// written twice; only a proven refusal moves on to a fresh one.
pub(super) fn send_key(row_key: &str, resends: u64) -> String {
    if resends == 0 {
        row_key.to_owned()
    } else {
        format!("{row_key}:resend-{resends}")
    }
}

pub(super) fn key(event: &ChildCompletion) -> String {
    outbox_key(&event.child.0, &event.event_id)
}

/// Stable identity of one child turn: the caller learns it from create and
/// reads the receipt by it.
pub fn outbox_key(child: &str, event_id: &str) -> String {
    let address = serde_json::to_vec(&(child, event_id)).expect("string tuple");
    format!(
        "parent-callback:{}",
        Sha256::digest(address)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}
