use super::*;

/// One attempt for one leased row.
pub(super) fn send_callback(
    bindings: &[std::sync::Arc<BoundOwner>],
    item: &OutboxItem,
    runtime: &tokio::runtime::Handle,
) -> Result<Option<Value>, ParentSinkError> {
    if let Some(session) = cloud_wait_session(&item.parent.0) {
        let sender = herder::application::browser_chat_parent::CloudCallbackSender::default();
        let sent = if item.payload["kind"] == "explicit_cloud_delivery" {
            let message = item.payload["message"]
                .as_str()
                .ok_or(ParentSinkError::unknown("invalid_callback"))?;
            sender.send_explicit(session, message, &item.request_key).map(Some)
        } else {
            ClaudeWebParent {
                session_id: session,
                sender: &sender,
            }
            .send(item)
        };
        return refusal_ends_the_row(sent);
    }
    let peer: DeliveryPeer = serde_json::from_value(item.payload["parent_peer"].clone())
        .map_err(|_| ParentSinkError::unknown("callback_parent_unknown"))?;
    let mut routes = bindings
        .iter()
        .filter(|b| {
            b.adapter_available
                && b.instance.node.0 == peer.host_id
                && harness_serves(&b.harness, &peer.harness)
        })
        .filter_map(|b| {
            callback_parent_route(b, &peer, runtime)
                .ok()
                .map(|(reference, address)| (b, reference, address))
        });
    let Some((binding, reference, parent_address)) = routes.next() else {
        return Err(ParentSinkError::unknown("no_callback_route"));
    };
    if routes.next().is_some() {
        return Err(ParentSinkError::unknown("ambiguous_callback_route"));
    }
    let routed = OutboxItem {
        parent: reference,
        ..item.clone()
    };
    AppServerParent {
        binding,
        address: parent_address,
        runtime,
    }
    .send(&routed)
}

/// A session that surely took nothing closes the row as failed: left open it
/// would look like a message that may have arrived, and a warning about it
/// would go to the same closed session.
pub(super) fn refusal_ends_the_row(
    sent: Result<Option<Value>, ParentSinkError>,
) -> Result<Option<Value>, ParentSinkError> {
    match sent {
        Err(error) if session_refused(error.code) => Ok(Some(json!({"outcome":error.code}))),
        sent => sent,
    }
}

/// Leased rows are sent here, apart from the scan. The delivery key is stable,
/// so a retry after a lost answer meets the stored intent of that key instead
/// of a second submit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CallbackRetryAdmission {
    Allow,
    ReadHolds,
    Deny,
}

pub(super) fn callback_retry_admission(
    kind: Option<&str>,
    hold_clear: Option<Result<bool, ()>>,
) -> CallbackRetryAdmission {
    use CallbackRetryAdmission::{Allow, Deny, ReadHolds};
    if kind != Some("explicit_cloud_delivery") {
        return Allow;
    }
    match hold_clear {
        None => ReadHolds,
        Some(Ok(true)) => Allow,
        Some(Ok(false) | Err(())) => Deny,
    }
}

pub(super) fn deliver_pending(bindings: &[std::sync::Arc<BoundOwner>], runtime: &tokio::runtime::Handle) -> usize {
    let mut authorities = HashSet::new();
    let mut sent = 0usize;
    for owner in bindings
        .iter()
        .filter(|b| b.adapter_available)
        .filter(|b| authorities.insert(&b.policy.db))
    {
        let Ok(authority) = ScopedAuthority::new(
            owner.policy.db.clone(),
            owner.policy.gate.clone(),
            owner.policy.generation.clone(),
        ) else {
            continue;
        };
        sent += completion::deliver_due_if(
            &authority,
            now,
            |item, connection| {
                use CallbackRetryAdmission::{Allow, Deny, ReadHolds};
                let kind = item.payload["kind"].as_str();
                match callback_retry_admission(kind, None) {
                    Allow => true,
                    Deny => false,
                    ReadHolds => {
                        let scope = format!("session:{}", item.parent.0);
                        let hold_clear: Result<bool, ()> = connection
                            .query_row(
                                "SELECT NOT (EXISTS(SELECT 1 FROM humanstop_holds WHERE released_at IS NULL AND scope_ref IN ('global', ?1)) OR EXISTS(SELECT 1 FROM holds WHERE released_at IS NULL AND session_ref IN ('global', ?2)))",
                                rusqlite::params![scope, item.parent.0],
                                |row| row.get(0),
                            )
                            .map_err(|_| ());
                        callback_retry_admission(kind, Some(hold_clear)) == Allow
                    }
                }
            },
            |item| send_callback(bindings, item, runtime),
            |line| herder::application::log_queue::line(format!("{line}")),
        );
    }
    sent
}
