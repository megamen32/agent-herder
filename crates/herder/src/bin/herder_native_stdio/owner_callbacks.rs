//! Parent completion delivery runs independently of both the create request and child turn.
use super::{
    owner_opencode::BoundOwner,
    owner_reads::{authorize_reference, read_store},
};
use herder::{
    application::{
        claude_web_parent::{
            ClaudeCliCloudSessionSender, ClaudeWebParent, CloudCompletion, is_claude_web,
        },
        completion::{Admission, CompletionCore, OutboxItem, ParentSink, ParentSinkError},
        completion_message::render,
        scoped_stop::ScopedAuthority,
    },
    domain::{address::SessionAddress, completion::ChildCompletion},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{sync::Weak, time::Duration};

fn now() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

struct AppServerParent<'a> {
    binding: &'a BoundOwner,
    address: SessionAddress,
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
            .prepare_callback_parent(&self.address)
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
    completion: Option<CloudCompletion>,
}
fn tracked_children(binding: &BoundOwner) -> Result<Vec<TrackedChild>, &'static str> {
    use herder::application::scoped_stop::attribution::AttributionRecord;
    let db = read_store(&binding.policy)?;
    let mut statement = db.prepare(
        "SELECT b.session_ref,s.value_json,b.native_session_id,
                s.scope=json_array('cloud-completion',b.session_ref) FROM session_bindings b
         JOIN lineage l ON l.session_ref=b.session_ref
         JOIN humanstop_sessions h ON h.session_ref=b.session_ref
         JOIN settings s ON (s.scope=json_array('attribution',b.session_ref) AND s.setting_key='created_by')
             OR s.scope=json_array('cloud-completion',b.session_ref)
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
                    r.get::<_, bool>(3)?,
                ))
            },
        )
        .map_err(|_| "callback_store_unavailable")?;
    let mut result = Vec::new();
    for row in rows {
        let (reference, raw, native_session_id, explicit) =
            row.map_err(|_| "callback_store_unavailable")?;
        let (parent, completion) = if explicit {
            let Ok(callback) = serde_json::from_str::<CloudCompletion>(&raw) else {
                continue;
            };
            if !is_claude_web(&callback.sender) {
                continue;
            }
            (Some(callback.sender.clone()), Some(callback))
        } else {
            (
                serde_json::from_str::<AttributionRecord>(&raw)
                    .ok()
                    .filter(|record| !record.callback_disabled)
                    .and_then(|record| record.created_by_session),
                None,
            )
        };
        if let Some(parent) = parent {
            result.push(TrackedChild {
                reference,
                parent,
                completion,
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

fn callback_parent_route(
    binding: &BoundOwner,
    parent: &herder::mcp::catalog::DeliveryPeer,
    runtime: &tokio::runtime::Handle,
) -> Result<(herder::domain::address::SessionRef, SessionAddress), &'static str> {
    if parent.host_id != binding.instance.node.0 || parent.harness != binding.harness {
        return Err("parent_profile_mismatch");
    }
    if let Ok((reference, address, _)) = authorize_reference(
        &binding.identity,
        &binding.policy,
        &binding.instance,
        &parent.native_session_id,
    ) {
        return Ok((reference, address));
    }

    let digest = Sha256::digest(parent.native_session_id.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let request = herder::mcp::catalog::dispatch(
        "session",
        json!({
            "action": "register",
            "instance_ref": binding.instance.instance_id,
            "native_session_id": parent.native_session_id,
            "request_key": format!("callback-parent-register:{digest}")
        }),
    )
    .map_err(|_| "callback_parent_registration_unknown")?;
    let Some(result) = runtime.block_on(binding.server.panel_call(request)) else {
        return Err("callback_parent_registration_unknown");
    };
    if result.is_error == Some(true) {
        return Err("callback_parent_registration_unknown");
    }
    authorize_reference(
        &binding.identity,
        &binding.policy,
        &binding.instance,
        &parent.native_session_id,
    )
    .map(|(reference, address, _)| (reference, address))
}

use super::owner_callback_turns::ObservedTurn;

fn cloud_message(name: &str, id: &str, turn: &ObservedTurn) -> String {
    let (outcome, detail) = match turn.status.as_str() {
        "failed" => (
            "failed",
            turn.failure
                .clone()
                .unwrap_or_else(|| "FAILED (failed): failed".into()),
        ),
        "stopped" => (
            "interrupted",
            turn.failure
                .clone()
                .unwrap_or_else(|| "FAILED (interrupted): interrupted".into()),
        ),
        "retrying" => (
            "retrying",
            "turn failed with capacity, herder retrying (attempt 1)".into(),
        ),
        "completed" => (
            "completed",
            match turn
                .last_assistant
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(answer) if turn.enrolled_turn != turn.turn_id => {
                    format!("finished after retry: {answer}")
                }
                Some(answer) => format!("finished: {answer}"),
                None => "completed without an assistant response".to_owned(),
            },
        ),
        _ => ("unknown", turn.status.clone()),
    };
    format!("[herder callback] Codex {name} ({id}) outcome={outcome}: {detail}")
}

#[cfg(test)]
mod callback_tests {
    use super::*;
    #[test]
    fn cloud_outcomes() {
        use super::super::owner_callback_turns::terminal_turns;
        let thread = json!({"turns":[
            {"id":"a","status":"inProgress","error":{"codexErrorInfo":"serverOverloaded",
             "message":"Selected model is at capacity. Bearer fixture"},"items":[
             {"type":"agentMessage","phase":"commentary","text":"stale"}]},
            {"id":"b","status":"failed","error":{"message":"another failure"}},
            {"id":"c","status":"completed","items":[{"type":"agentMessage","phase":"final_answer","text":"done"}]},
            {"id":"d","status":"interrupted"},
            {"id":"e","status":"aborted"},
            {"id":"f","status":"completed","items":[{"type":"agentMessage","phase":"commentary","text":"stale"}]}
        ]});
        let retries = ["b", "c", "e"].map(str::to_owned).into();
        let outcomes: Vec<_> = terminal_turns(&thread, &retries)
            .iter()
            .map(|turn| cloud_message("probe", "child", turn))
            .collect();
        assert_eq!(
            outcomes,
            [
                "[herder callback] Codex probe (child) outcome=failed: FAILED (server_overloaded): Selected model is at capacity. [redacted]",
                "[herder callback] Codex probe (child) outcome=retrying: turn failed with capacity, herder retrying (attempt 1)",
                "[herder callback] Codex probe (child) outcome=failed: FAILED (failed): another failure",
                "[herder callback] Codex probe (child) outcome=completed: finished after retry: done",
                "[herder callback] Codex probe (child) outcome=interrupted: FAILED (interrupted): interrupted",
                "[herder callback] Codex probe (child) outcome=interrupted: FAILED (aborted): aborted",
                "[herder callback] Codex probe (child) outcome=completed: completed without an assistant response",
            ]
        );
    }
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
        let cloud_sender = ClaudeCliCloudSessionSender::default();
        let explicit: std::collections::HashSet<_> = children
            .iter()
            .filter_map(|child| {
                child
                    .completion
                    .as_ref()
                    .map(|callback| (child.reference.clone(), callback.turn_id.clone()))
            })
            .collect();
        for TrackedChild {
            reference,
            parent,
            target,
            completion,
        } in children
        {
            if cyclic(&target, &edges[&policy.principal.0]) {
                continue;
            }
            let Ok((child, address, _)) = authorize_reference(
                &child_owner.identity,
                policy,
                &child_owner.instance,
                &reference,
            ) else {
                continue;
            };
            let (parent_ref, sink): (_, Box<dyn ParentSink + '_>) = if is_claude_web(&parent) {
                (
                    herder::domain::address::SessionRef(format!(
                        "claude-web:{}",
                        parent.native_session_id
                    )),
                    Box::new(ClaudeWebParent {
                        session_id: &parent.native_session_id,
                        sender: &cloud_sender,
                    }),
                )
            } else {
                let mut routes = bindings
                    .iter()
                    .filter(|b| {
                        b.policy.principal == policy.principal
                            && b.harness == parent.harness
                            && b.instance.node.0 == parent.host_id
                    })
                    .filter_map(|b| {
                        callback_parent_route(b, &parent, runtime)
                            .ok()
                            .map(|(reference, address)| (b, reference, address))
                    });
                let Some((binding, reference, parent_address)) = routes.next() else {
                    continue;
                };
                if routes.next().is_some() || parent_address == address {
                    continue;
                }
                (
                    reference,
                    Box::new(AppServerParent {
                        binding,
                        address: parent_address,
                        runtime,
                    }),
                )
            };
            let Ok(turns) = child_owner.callback_turns(&address, &child) else {
                continue;
            };
            for turn in turns {
                if completion.as_ref().is_some_and(|callback| {
                    callback.turn_id != turn.enrolled_turn || turn.status == "needs_input"
                }) || (completion.is_none()
                    && explicit.contains(&(reference.clone(), turn.enrolled_turn.clone())))
                {
                    continue;
                }
                let event = ChildCompletion {
                    event_id: turn.turn_id.clone(),
                    child: child.clone(),
                    parent: Some(parent_ref.clone()),
                    confirmed: true,
                    parent_stopped: false,
                };
                let message = if is_claude_web(&parent) {
                    let name = completion
                        .as_ref()
                        .and_then(|item| item.name.as_deref())
                        .or(turn.title.as_deref())
                        .unwrap_or("session");
                    cloud_message(name, &address.native_session_id, &turn)
                } else if turn.failure.is_some() || turn.status == "retrying" {
                    format!(
                        "[Herder] Child {} {}",
                        address.native_session_id,
                        cloud_message("session", &address.native_session_id, &turn)
                    )
                } else {
                    render(
                        &address.native_session_id,
                        turn.title.as_deref(),
                        &turn.status,
                        turn.last_assistant.as_deref(),
                        turn.cause.as_deref(),
                    )
                };
                let lease = authority.callback_store(|writer| {
                    let mut core = CompletionCore::new(writer, now);
                    match core.accept_payload(&event, json!({"message":message})) {
                        Ok(Admission::Accepted | Admission::Duplicate) => core
                            .acquire_lease(
                                &event,
                                if is_claude_web(&parent) {
                                    600_000
                                } else {
                                    120_000
                                },
                            )
                            .ok(),
                        _ => None,
                    }
                });
                let Ok(Some(lease)) = lease else { continue };
                let sent = sink.send(&lease.item);
                let settled = authority.settle_callback(|writer| {
                    let mut core = CompletionCore::new(writer, now);
                    match sent {
                        Ok(receipt) => core.complete(&event, lease, receipt),
                        Err(error) => {
                            eprintln!("parent completion callback unconfirmed: {}", error.code);
                            core.release(&event, lease, &error)
                        }
                    }
                });
                if !matches!(settled, Ok(Ok(true))) {
                    eprintln!("parent completion callback outcome remains unsettled");
                }
            }
        }
    }
}

// A grant is recorded before delivery. An unknown ACK leaves it eligible
// for a bounded retry, including when the owner process restarts.
fn scan_leases(bindings: &[BoundOwner], runtime: &tokio::runtime::Handle) {
    use herder::application::lease_queue::{self, Operation};
    let dir = lease_queue::directory();
    let Ok(resources) = lease_queue::resources(&dir) else {
        return;
    };
    for resource in resources {
        let snapshot = lease_queue::apply(&dir, &resource, Operation::Status, now() / 1000);
        let entry = &snapshot["holder"];
        if entry["notification_pending"] != true {
            continue;
        }
        let (Some(id), Some(session)) = (entry["queue_id"].as_str(), entry["session_id"].as_str())
        else {
            continue;
        };
        let mut routes = bindings
            .iter()
            .filter(|b| b.adapter_available)
            .filter_map(|b| {
                authorize_reference(&b.identity, &b.policy, &b.instance, session)
                    .ok()
                    .map(|(reference, address, _)| (b, reference, address))
            });
        let Some((binding, reference, address)) = routes.next() else {
            continue;
        };
        if routes.next().is_some() {
            continue;
        }
        // Multiple stdio processes may observe the same files. Leave a
        // grant for the serving owner when this adapter cannot reattach.
        if binding.prepare_callback_parent(&address).is_err() {
            continue;
        }
        let result = lease_queue::apply(
            &dir,
            &resource,
            Operation::TakeNotification(id.into()),
            now() / 1000,
        );
        let Some(ttl) = result["grant"]["ttl"].as_u64() else {
            continue;
        };
        let minutes = ttl as f64 / 60.0;
        let message = format!(
            "lease {resource} granted to you; you are now the holder; release when done (TTL {minutes} min, heartbeat to extend)"
        );
        let item = OutboxItem {
            parent: reference.clone(),
            child: reference,
            event_id: "grant".into(),
            request_key: format!("lease-grant:{resource}:{id}"),
            payload: json!({"message":message}),
        };
        let sink = AppServerParent {
            binding,
            address,
            runtime,
        };
        match sink.send(&item) {
            Ok(_) => {
                lease_queue::apply(&dir, &resource, Operation::Confirm(id.into()), now() / 1000);
            }
            Err(e) => eprintln!("lease grant callback unconfirmed: {}", e.code),
        }
    }
}

/// Cloud-completion enrollments the local TypeScript daemon spooled on this
/// host. Ingesting them here keeps callback registration free of any network
/// hop (GPTAdmin is not on the path); the owner identity, policy and authority
/// gate are the same ones a remote `session register` call would use.
const SPOOL_MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;

fn spool_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(|home| {
        std::path::PathBuf::from(home).join(".local/state/agent-herder/cloud-completion-spool")
    })
}

#[derive(Debug, PartialEq)]
enum SpoolEntry {
    Drop(&'static str),
    Register {
        instance_ref: String,
        arguments: Value,
    },
}

fn spool_entry(raw: &[u8], now_ms: u64) -> SpoolEntry {
    let Ok(Value::Object(mut value)) = serde_json::from_slice::<Value>(raw) else {
        return SpoolEntry::Drop("invalid_json");
    };
    let created = value
        .remove("created_at_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if created == 0 || now_ms.saturating_sub(created) > SPOOL_MAX_AGE_MS {
        return SpoolEntry::Drop("expired");
    }
    if value.get("action").and_then(Value::as_str) != Some("register")
        || value
            .get("native_session_id")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        || value
            .get("request_key")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        || value.get("cloud_completion").is_none()
    {
        return SpoolEntry::Drop("invalid_entry");
    }
    let Some(instance_ref) = value
        .get("instance_ref")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return SpoolEntry::Drop("invalid_entry");
    };
    SpoolEntry::Register {
        instance_ref,
        arguments: Value::Object(value),
    }
}

async fn ingest_spool(owners: &[BoundOwner]) {
    let Some(dir) = spool_dir() else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read(&path) else {
            continue;
        };
        let (instance_ref, arguments) = match spool_entry(&raw, now()) {
            SpoolEntry::Drop(reason) => {
                eprintln!(
                    "cloud completion spool dropped {}: {reason}",
                    path.display()
                );
                let _ = std::fs::remove_file(&path);
                continue;
            }
            SpoolEntry::Register {
                instance_ref,
                arguments,
            } => (instance_ref, arguments),
        };
        // Another owner process on this host may own that instance.
        let Some(owner) = owners
            .iter()
            .find(|o| o.instance.instance_id == instance_ref)
        else {
            continue;
        };
        let request = match herder::mcp::catalog::dispatch("session", arguments) {
            Ok(request) => request,
            Err(error) => {
                eprintln!(
                    "cloud completion spool dropped {}: {error:?}",
                    path.display()
                );
                let _ = std::fs::remove_file(&path);
                continue;
            }
        };
        let result = owner.server.panel_call(request).await;
        let enrolled = result.as_ref().is_some_and(|r| {
            r.is_error != Some(true)
                && r.structured_content
                    .as_ref()
                    .and_then(|v| v.get("cloud_completion_enrolled"))
                    .and_then(Value::as_bool)
                    == Some(true)
        });
        if enrolled {
            let _ = std::fs::remove_file(&path);
        } else {
            let detail = result
                .and_then(|r| r.structured_content)
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unsupported".into());
            eprintln!(
                "cloud completion spool enrollment pending {}: {}",
                path.display(),
                detail.chars().take(300).collect::<String>()
            );
        }
    }
}

pub(super) fn start(bindings: Weak<Vec<BoundOwner>>) {
    let cloud_bindings = bindings.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(owners) = cloud_bindings.upgrade() else {
                break;
            };
            // A restart can pick a different primary if an adapter is offline.
            let mut authorities = std::collections::HashSet::new();
            for owner in owners
                .iter()
                .filter(|owner| authorities.insert(&owner.policy.db))
            {
                owner.server.poll_codex_cloud().await;
            }
        }
    });
    let lease_bindings = bindings.clone();
    let lease_runtime = tokio::runtime::Handle::current();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(owners) = lease_bindings.upgrade() else {
                break;
            };
            let runtime = lease_runtime.clone();
            let _ = tokio::task::spawn_blocking(move || scan_leases(&owners, &runtime)).await;
        }
    });
    let runtime = tokio::runtime::Handle::current();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(owners) = bindings.upgrade() else {
                break;
            };
            ingest_spool(&owners).await;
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

    #[test]
    fn spooled_enrollment_becomes_a_local_register_call() {
        let now = 1_800_000_000_000;
        let raw = json!({
            "action": "register", "instance_ref": "codex-100", "native_session_id": "019a",
            "request_key": "cloud-completion:019a:turn", "created_at_ms": now - 1000,
            "cloud_completion": {"sender": {"hostId": "claude-web", "harness": "claude",
                "nativeSessionId": "session_01abc"}, "turn_id": "turn", "name": "w1"},
        })
        .to_string();
        let SpoolEntry::Register {
            instance_ref,
            arguments,
        } = spool_entry(raw.as_bytes(), now)
        else {
            panic!("valid spool entry rejected");
        };
        assert_eq!(instance_ref, "codex-100");
        assert!(arguments.get("created_at_ms").is_none());
        let request =
            herder::mcp::catalog::dispatch("session", arguments).expect("register request");
        assert!(matches!(
            request.request,
            herder::mcp::catalog::Request::Session(herder::mcp::catalog::Session::Register {
                cloud_completion: Some(_),
                ..
            })
        ));
        assert_eq!(
            spool_entry(raw.as_bytes(), now + SPOOL_MAX_AGE_MS + 2000),
            SpoolEntry::Drop("expired")
        );
        assert_eq!(
            spool_entry(b"not json", now),
            SpoolEntry::Drop("invalid_json")
        );
    }
}
