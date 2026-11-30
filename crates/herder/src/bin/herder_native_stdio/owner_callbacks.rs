//! Parent completion delivery runs independently of both the create request and child turn.
use super::{
    owner_opencode::BoundOwner,
    owner_reads::{authorize_reference, read_store},
};
use herder::{
    application::{
        completion::{Admission, CompletionCore, OutboxItem, ParentSink, ParentSinkError},
        completion_message::render,
        scoped_stop::ScopedAuthority,
    },
    domain::{address::SessionAddress, completion::ChildCompletion},
};
use serde_json::{Value, json};
use std::{sync::Weak, time::Duration};

fn now() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

struct AppServerParent<'a> {
    binding: &'a BoundOwner,
    address: &'a SessionAddress,
    runtime: &'a tokio::runtime::Handle,
}

impl ParentSink for AppServerParent<'_> {
    fn send(&self, item: &OutboxItem) -> Result<Option<Value>, ParentSinkError> {
        let mode = self
            .binding
            .callback_mode
            .clone()
            .ok_or(ParentSinkError::unknown("parent_unsupported"))?;
        self.binding
            .prepare_callback_parent(self.address)
            .map_err(ParentSinkError::unknown)?;
        let message = item.payload["message"]
            .as_str()
            .ok_or(ParentSinkError::unknown("invalid_callback"))?;
        self.runtime
            .block_on(self.binding.server.callback_deliver(
                &item.parent,
                &item.request_key,
                message,
                mode,
            ))
            .map(Some)
            .map_err(ParentSinkError::unknown)
    }
}

// This query is a read-only hint. Recheck the child and parent grants before
// using either address. Unattributed roots require no adapter or gate call.
struct TrackedChild {
    reference: String,
    target: herder::mcp::catalog::DeliveryPeer,
    parent: herder::mcp::catalog::DeliveryPeer,
}
fn tracked_children(binding: &BoundOwner) -> Result<Vec<TrackedChild>, &'static str> {
    use herder::application::scoped_stop::attribution::AttributionRecord;
    let db = read_store(&binding.policy)?;
    let mut statement = db.prepare(
        "SELECT b.session_ref,s.value_json,b.native_session_id FROM session_bindings b
         JOIN lineage l ON l.session_ref=b.session_ref
         JOIN humanstop_sessions h ON h.session_ref=b.session_ref
         JOIN settings s ON s.scope=json_array('attribution',b.session_ref) AND s.setting_key='created_by'
         WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND h.authority_generation=?4"
    ).map_err(|_| "callback_store_unavailable")?;
    let rows = statement
        .query_map(
            rusqlite::params![
                binding.policy.principal.0,
                binding.instance.node.0,
                binding.instance.instance_id,
                binding.policy.generation
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .map_err(|_| "callback_store_unavailable")?;
    let mut result = Vec::new();
    for row in rows {
        let (reference, raw, native_session_id) = row.map_err(|_| "callback_store_unavailable")?;
        if let Ok(record) = serde_json::from_str::<AttributionRecord>(&raw)
            && !record.callback_disabled
            && let Some(parent) = record.created_by_session
        {
            result.push(TrackedChild {
                reference,
                parent,
                target: herder::mcp::catalog::DeliveryPeer {
                    host_id: binding.instance.node.0.clone(),
                    harness: binding.harness.clone(),
                    native_session_id,
                },
            });
        }
    }
    Ok(result)
}

fn cyclic<T: Eq + std::hash::Hash>(root: &T, parents: &std::collections::HashMap<T, T>) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut next = root;
    while let Some(parent) = parents.get(next) {
        if !seen.insert(next) {
            return true;
        }
        next = parent;
    }
    false
}

fn scan(bindings: &[BoundOwner], runtime: &tokio::runtime::Handle) {
    let groups: Vec<_> = bindings
        .iter()
        .filter(|b| b.adapter_available)
        .filter_map(|b| tracked_children(b).ok().map(|children| (b, children)))
        .collect();
    let mut edges = std::collections::HashMap::<_, std::collections::HashMap<_, _>>::new();
    for (binding, children) in &groups {
        let parents = edges.entry(&binding.policy.principal.0).or_default();
        for child in children {
            parents.insert(child.target.clone(), child.parent.clone());
        }
    }
    for (child_owner, children) in groups {
        let policy = &child_owner.policy;
        let Ok(authority) = ScopedAuthority::new(
            policy.db.clone(),
            policy.gate.clone(),
            policy.generation.clone(),
        ) else {
            continue;
        };
        for TrackedChild {
            reference,
            parent,
            target,
        } in children
        {
            if cyclic(&target, &edges[&policy.principal.0]) {
                continue;
            }
            let mut routes = bindings
                .iter()
                .filter(|b| {
                    b.policy.principal == policy.principal
                        && b.harness == parent.harness
                        && b.instance.node.0 == parent.host_id
                })
                .filter_map(|b| {
                    authorize_reference(
                        &b.identity,
                        &b.policy,
                        &b.instance,
                        &parent.native_session_id,
                    )
                    .ok()
                    .map(|(reference, address, _)| (b, reference, address))
                });
            let Some((binding, parent_ref, parent_address)) = routes.next() else {
                continue;
            };
            let Ok((child, address, _)) = authorize_reference(
                &child_owner.identity,
                policy,
                &child_owner.instance,
                &reference,
            ) else {
                continue;
            };
            if routes.next().is_some() || parent_address == address {
                continue;
            }
            let Ok(turns) = child_owner.callback_turns(&address, &child) else {
                continue;
            };
            let sink = AppServerParent {
                binding,
                address: &parent_address,
                runtime,
            };
            for turn in turns {
                let event = ChildCompletion {
                    event_id: turn.turn_id,
                    child: child.clone(),
                    parent: Some(parent_ref.clone()),
                    confirmed: true,
                    parent_stopped: false,
                };
                let message = render(
                    &address.native_session_id,
                    turn.title.as_deref(),
                    &turn.status,
                    turn.last_assistant.as_deref(),
                    turn.cause.as_deref(),
                );
                let lease = authority.callback_store(|writer| {
                    let mut core = CompletionCore::new(writer, now);
                    match core.accept_payload(&event, json!({"message":message})) {
                        Ok(Admission::Accepted | Admission::Duplicate) => {
                            core.acquire_lease(&event, 120_000).ok()
                        }
                        _ => None,
                    }
                });
                let Ok(Some(lease)) = lease else { continue };
                let sent = sink.send(&lease.item);
                let _ = authority.callback_store(|writer| {
                    let mut core = CompletionCore::new(writer, now);
                    match sent {
                        Ok(receipt) => {
                            let _ = core.complete(&event, lease, receipt);
                        }
                        Err(_) => {
                            let _ = core.release(&event, lease);
                        }
                    }
                });
            }
        }
    }
}

pub(super) fn start(bindings: Weak<Vec<BoundOwner>>) {
    let runtime = tokio::runtime::Handle::current();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(owners) = bindings.upgrade() else {
                break;
            };
            let runtime = runtime.clone();
            let _ = tokio::task::spawn_blocking(move || scan(&owners, &runtime)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adopted_parents_cannot_wake_each_other_in_a_cycle() {
        let parents = std::collections::HashMap::from([("a", "b"), ("b", "a"), ("leaf", "root")]);
        assert!(cyclic(&"a", &parents));
        assert!(!cyclic(&"leaf", &parents));
    }
}
