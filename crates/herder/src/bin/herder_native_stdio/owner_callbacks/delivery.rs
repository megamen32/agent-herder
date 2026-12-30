use super::*;
use herder::application::coordination::{
    callback_follow::CallbackFollows, channel_store::ChannelStore, mailbox_home,
};
use rusqlite::OptionalExtension;

fn read_follows() -> Result<CallbackFollows, ()> {
    // A remote mail home cannot be surveyed from a local topic directory.
    if std::env::var_os(mailbox_home::VARIABLE).is_some_and(|home| !home.is_empty()) {
        return Err(());
    }
    ChannelStore::from_env().map_or_else(
        || Ok(CallbackFollows::default()),
        |store| CallbackFollows::read(&store).map_err(|_| ()),
    )
}

fn follows_child(follows: &CallbackFollows, item: &OutboxItem, db: &rusqlite::Connection) -> bool {
    let child_native = db.query_row(
        "SELECT native_session_id FROM session_bindings WHERE session_ref=?1",
        [&item.child.0],
        |row| row.get::<_, String>(0),
    ).optional();
    let Ok(child_native) = child_native else { return true; };
    let parent_native = item.payload["parent_peer"]["nativeSessionId"].as_str().unwrap_or(&item.parent.0);
    follows.contains(&item.parent.0, parent_native, &item.child.0, child_native.as_deref().unwrap_or(&item.child.0))
}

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
    use super::route_pick::{Pick, Step, pick};
    let candidates = parent_candidates(bindings, &peer);
    type Found = (herder::domain::address::SessionRef, SessionAddress);
    let attempt = |route: &dyn Fn(&BoundOwner) -> Result<Found, &'static str>| {
        candidates
            .iter()
            .map(|b| (b.instance.instance_id.clone(), route(b).map(|found| (*b, found))))
            .collect::<Vec<_>>()
    };
    // A parent bound to one owner is taken from that owner. Only when none has
    // it bound may an owner register it, so a second owner of the same harness
    // does not adopt it as well.
    let picked = match pick(Step::Bound, attempt(&|b| bound_parent_route(b, &peer))) {
        Pick::Failed(_) => pick(
            Step::Registered,
            attempt(&|b| callback_parent_route(b, &peer, runtime)),
        ),
        bound => bound,
    };
    let (binding, (reference, parent_address)) = match picked {
        Pick::One(route) => route,
        Pick::Ambiguous => return Err(ParentSinkError::unknown("ambiguous_callback_route")),
        Pick::Failed(error) => return Err(error),
    };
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

/// The owners that may serve the parent: up, on its host, of its harness.
pub(super) fn parent_candidates<'a>(
    bindings: &'a [std::sync::Arc<BoundOwner>],
    peer: &DeliveryPeer,
) -> Vec<&'a BoundOwner> {
    bindings
        .iter()
        .filter(|b| {
            b.adapter_available
                && b.instance.node.0 == peer.host_id
                && harness_serves(&b.harness, &peer.harness)
        })
        .map(|b| b.as_ref())
        .collect()
}

/// What create answers for a parent: the bound lookup of delivery, without
/// the registration that needs an adapter call.
pub(super) fn parent_promise(
    bindings: &[std::sync::Arc<BoundOwner>],
    peer: &DeliveryPeer,
) -> Result<(), String> {
    super::route_pick::promise(
        parent_candidates(bindings, peer)
            .into_iter()
            .map(|b| (b.instance.instance_id.clone(), bound_parent_route(b, peer).map(|_| ())))
            .collect(),
    )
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
    let follows = std::cell::OnceCell::new();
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
        sent += completion::deliver_due_with_follows(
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
            |item, db| follows.get_or_init(read_follows).as_ref()
                .map_or(true, |snapshot| follows_child(snapshot, item, db)),
            |item| send_callback(bindings, item, runtime),
            |line| herder::application::log_queue::line(format!("{line}")),
        );
    }
    sent
}
