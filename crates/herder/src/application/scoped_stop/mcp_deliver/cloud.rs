use super::*;

pub(super) fn delivery_suffix(principal: &str, session_ref: &str, request_key: &str) -> String {
    let identity = serde_json::to_vec(&("mcp-deliver-v1", principal, session_ref, request_key))
        .expect("string tuple serializes");
    Sha256::digest(identity)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The cloud queues every message itself, so `start` and `queue` are the same
/// send; it cannot steer the running turn. `extras` (attachments, settings, an
/// expected turn) have no cloud counterpart.
pub(super) fn cloud_request_accepted(
    message: &str,
    request_key: &str,
    mode: &catalog::DeliveryMode,
    extras: bool,
) -> bool {
    let key_ok = !request_key.is_empty()
        && request_key.len() <= 4096
        && !request_key.chars().any(char::is_control);
    key_ok && !message.is_empty() && !extras && *mode != catalog::DeliveryMode::Current
}

pub(super) fn cloud_delivery_child(principal: &str, session: &str) -> SessionRef {
    let identity = serde_json::to_vec(&(principal, session)).expect("string tuple serializes");
    SessionRef(format!(
        "cloud-delivery:{}",
        Sha256::digest(identity)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

pub(super) fn cloud_delivery_status(status: serde_json::Value) -> Result<serde_json::Value, &'static str> {
    if status["state"] == "unknown" || status["last_attempt"]["outcome"] == "sending" {
        Err("delivery_state_unknown")
    } else {
        Ok(status)
    }
}

pub(super) fn cloud_delivery(
    authority: &ScopedAuthority,
    principal: &str,
    session: &str,
    message: &str,
    request_key: &str,
    send: impl FnOnce() -> Result<serde_json::Value, crate::application::completion::ParentSinkError>,
) -> Result<serde_json::Value, &'static str> {
    use crate::{
        application::completion::{Admission, CompletionCore, outbox_key, outbox_status},
        domain::completion::ChildCompletion,
    };
    let child = cloud_delivery_child(principal, session);
    let parent = SessionRef(format!("claude-web:{session}"));
    let event = ChildCompletion {
        event_id: request_key.into(),
        child: child.clone(),
        parent: Some(parent),
        confirmed: true,
        parent_stopped: false,
    };
    let key = outbox_key(&child.0, request_key);
    let payload = json!({"kind":"explicit_cloud_delivery","message":message});
    let admission = authority
        .callback_store(|writer| {
            let held: bool = writer
                .connection()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE released_at IS NULL AND scope_ref IN ('global', ?1)) OR EXISTS(SELECT 1 FROM holds WHERE released_at IS NULL AND session_ref IN ('global', ?2))",
                    rusqlite::params![format!("session:{}", event.parent.as_ref().unwrap().0), event.parent.as_ref().unwrap().0],
                    |row| row.get(0),
                )
                .map_err(|_| "store_unavailable")?;
            if held {
                return Err("delivery_blocked");
            }
            CompletionCore::new(writer, now_ms)
                .accept_delivery(&event, payload)
                .map_err(|_| "store_unavailable")
        })
        .map_err(|_| "store_unavailable")?
        ?;
    match admission {
        Admission::Conflict => return Err("idempotency_conflict"),
        Admission::Invalid => return Err("invalid_request"),
        Admission::TooLarge => return Err("payload_too_large"),
        Admission::Accepted | Admission::Duplicate => {}
    }
    let existing = authority
        .callback_store(|writer| outbox_status(writer.connection(), &key))
        .map_err(|_| "delivery_state_unknown")?;
    if existing
        .as_ref()
        .is_some_and(|status| status["finished"] == true)
    {
        return Ok(existing.unwrap());
    }
    let lease = authority
        .callback_store(|writer| CompletionCore::new(writer, now_ms).acquire_lease(&event, 600_000))
        .map_err(|_| "delivery_state_unknown")?;
    let Ok(lease) = lease else {
        return cloud_delivery_status(existing.ok_or("delivery_unavailable")?);
    };
    let attempted = send();
    let settled = authority
        .settle_callback(|writer| {
            let mut core = CompletionCore::new(writer, now_ms);
            match &attempted {
                Ok(receipt) => core.complete(&event, lease, Some(receipt.clone())),
                Err(error) if error.code == "cloud_session_not_found" => core.complete(
                    &event,
                    lease,
                    Some(json!({"outcome":"cloud_session_not_found"})),
                ),
                Err(error) => core.release(&event, lease, error),
            }
        })
        .map_err(|_| "delivery_state_unknown")?
        .map_err(|_| "delivery_state_unknown")?;
    if !settled {
        return Err("delivery_state_unknown");
    }
    let status = authority
        .callback_store(|writer| outbox_status(writer.connection(), &key))
        .map_err(|_| "delivery_state_unknown")?
        .ok_or("delivery_state_unknown")?;
    cloud_delivery_status(status)
}

