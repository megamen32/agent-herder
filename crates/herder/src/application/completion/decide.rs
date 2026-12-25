use super::*;

pub(super) fn cloud_callback(record: &Record) -> bool {
    record.item.parent.0.starts_with("claude-web:")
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
    (
        cloud && error.retry_at.is_none() && error.code != "cloud_sender_unreachable",
        if error.retry_at.is_some() {
            "retrying"
        } else {
            "failed"
        },
    )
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
