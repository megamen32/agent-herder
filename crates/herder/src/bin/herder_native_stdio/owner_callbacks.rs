//! Parent completion delivery runs independently of both the create request and child turn.
use super::{
    owner_opencode::BoundOwner,
    owner_reads::{IndexEnrichment, authorize_reference, read_store},
};
use herder::{
    application::{
        claude_web_parent::{ClaudeWebParent, CloudCompletion, cloud_wait_session, is_claude_web},
        completion::{
            self, CompletionCore, OutboxItem, ParentSink, ParentSinkError, harness_serves,
        },
        completion_message::render,
        scoped_stop::ScopedAuthority,
    },
    domain::{
        address::{InstanceRef, SessionAddress, SessionRef},
        completion::ChildCompletion,
    },
    mcp::catalog::DeliveryPeer,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Weak,
    time::Duration,
};

type DirtySession = (InstanceRef, String);

#[derive(Default)]
struct DirtySessions(HashSet<DirtySession>);

impl DirtySessions {
    fn mark(&mut self, instance: &InstanceRef, session: &str) {
        self.0.insert((instance.clone(), session.to_owned()));
    }

    fn take(&mut self) -> HashSet<DirtySession> {
        std::mem::take(&mut self.0)
    }
}

fn opencode_terminal_session(event: &Value) -> Option<&str> {
    if matches!(
        event.get("type")?.as_str()?,
        "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted"
    ) {
        event.pointer("/data/sessionID")?.as_str()
    } else {
        None
    }
}

fn sse_events(buffer: &mut Vec<u8>, chunk: &[u8]) -> Vec<Value> {
    buffer.extend_from_slice(chunk);
    let mut events = Vec::new();
    while let Some((end, separator)) = buffer
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .map(|end| (end, 4))
        .or_else(|| {
            buffer
                .windows(2)
                .position(|bytes| bytes == b"\n\n")
                .map(|end| (end, 2))
        })
    {
        let frame: Vec<_> = buffer.drain(..end + separator).collect();
        let data = String::from_utf8_lossy(&frame)
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim_start)
            .collect::<Vec<_>>()
            .join("\n");
        if let Ok(event) = serde_json::from_str(&data) {
            events.push(event);
        }
    }
    events
}

#[derive(Clone, Copy)]
enum ScanKind<'a> {
    Full,
    Reactive(&'a HashSet<DirtySession>),
    Legacy,
}

fn scan_includes(kind: ScanKind<'_>, owner: &BoundOwner, native_session_id: &str) -> bool {
    match kind {
        ScanKind::Full => true,
        ScanKind::Legacy => owner.callback_events.is_none(),
        ScanKind::Reactive(dirty) => dirty
            .iter()
            .any(|(instance, session)| instance == &owner.instance && session == native_session_id),
    }
}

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
    if parent.host_id != binding.instance.node.0
        || !harness_serves(&binding.harness, &parent.harness)
    {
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
        "session_register",
        json!({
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

fn cloud_message(harness: &str, name: &str, id: &str, turn: &ObservedTurn) -> String {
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
    let harness = match harness {
        "opencode" => "OpenCode",
        "codex" => "Codex",
        other => other,
    };
    format!("[herder callback] {harness} {name} ({id}) outcome={outcome}: {detail}")
}

#[cfg(test)]
mod callback_tests {
    use super::*;

    #[test]
    fn recorded_callback_is_skipped_before_native_history_read() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(scope TEXT, setting_key TEXT, value_json TEXT);")
            .unwrap();
        let child = "session:child";
        let turn = "enrolled-user";
        db.execute(
            "INSERT INTO settings(scope,setting_key,value_json) VALUES (?1,?2,?3)",
            rusqlite::params![
                "completion-outbox-v1",
                completion::outbox_key(child, turn),
                json!({
                    "item": {"child":child,"parent":"claude-web:parent","event_id":turn,
                        "request_key":"callback","payload":{}},
                    "attempts":0,"ready_at":0,"finished":false,"receipt":null
                })
                .to_string()
            ],
        )
        .unwrap();
        assert!(callback_recorded_in(&db, child, turn));
        assert!(!callback_recorded_in(&db, child, "another-turn"));
        assert!(skip_recorded_before_native_read(true, true));
    }

    #[test]
    fn codex_recovery_is_not_skipped_for_an_existing_outbox_row() {
        assert!(!skip_recorded_before_native_read(false, true));
    }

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
            .map(|turn| cloud_message("codex", "probe", "child", turn))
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

    #[test]
    fn cloud_outcome_uses_the_child_harness_label() {
        let turn = ObservedTurn {
            turn_id: "turn".into(),
            enrolled_turn: "turn".into(),
            status: "failed".into(),
            title: None,
            last_assistant: None,
            cause: None,
            failure: Some("FAILED (unrecognized_provider): Unknown provider".into()),
        };

        assert_eq!(
            cloud_message("opencode", "session", "child", &turn),
            "[herder callback] OpenCode session (child) outcome=failed: FAILED (unrecognized_provider): Unknown provider"
        );
    }
}

/// A chat parent hears only the newest outcome of a child. Every message lands
/// in a person's chat, so turns a newer turn already superseded are history:
/// a restart forgets which children it has read and would otherwise replay
/// each old failure as a fresh message.
fn reportable<T>(turns: impl Iterator<Item = T>, chat_parent: bool) -> Vec<T> {
    if chat_parent {
        turns.last().into_iter().collect()
    } else {
        turns.collect()
    }
}

#[cfg(test)]
mod reportable_tests {
    use super::reportable;

    #[test]
    fn a_chat_parent_hears_only_the_newest_outcome() {
        assert_eq!(
            reportable(["old", "older", "newest"].into_iter(), true),
            ["newest"]
        );
        assert!(reportable(std::iter::empty::<&str>(), true).is_empty());
    }

    #[test]
    fn a_session_parent_still_hears_every_turn() {
        assert_eq!(reportable(["a", "b"].into_iter(), false), ["a", "b"]);
    }
}

/// Full thread reads are the expensive part of a tick. A start or a restart
/// spreads its first pass over several ticks instead of holding one tick for
/// every child.
const FULL_READ_BUDGET: usize = 8;

const MAX_INDEX_REVISION_RETRIES: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CallbackStamp {
    native: i64,
    revision_conflicts: u8,
    retry_pending: bool,
}

impl CallbackStamp {
    fn settled(native: i64) -> Self {
        Self { native, revision_conflicts: 0, retry_pending: false }
    }
}

/// A conflict permits two fresh observations at the same native stamp. Each
/// consumes the normal scan budget, captures a new revision and reads again.
fn callback_stamp(
    previous: Option<CallbackStamp>,
    native: i64,
    enrichment: IndexEnrichment,
) -> CallbackStamp {
    match enrichment {
        IndexEnrichment::RevisionConflict => {
            let conflicts = previous.filter(|seen| seen.native == native)
                .map_or(0, |seen| seen.revision_conflicts).saturating_add(1);
            CallbackStamp {
                native,
                revision_conflicts: conflicts,
                retry_pending: conflicts <= MAX_INDEX_REVISION_RETRIES,
            }
        }
        IndexEnrichment::Applied | IndexEnrichment::Unavailable => CallbackStamp::settled(native),
    }
}

/// A native stamp can stay unchanged while a bounded index retry is pending.
fn unchanged<K: std::hash::Hash + Eq>(
    seen: &HashMap<K, CallbackStamp>,
    child: &K,
    stamp: Option<&i64>,
) -> bool {
    stamp.is_some_and(|stamp| seen.get(child)
        .is_some_and(|seen| seen.native == *stamp && !seen.retry_pending))
}

fn callback_recorded(binding: &BoundOwner, child: &str, turn: &str) -> bool {
    let Ok(db) = read_store(&binding.policy) else {
        return false;
    };
    callback_recorded_in(&db, child, turn)
}

fn callback_recorded_in(db: &rusqlite::Connection, child: &str, turn: &str) -> bool {
    let key = completion::outbox_key(child, turn);
    completion::outbox_status(db, &key).is_some()
}

fn skip_recorded_before_native_read(native_opencode: bool, recorded: bool) -> bool {
    native_opencode && recorded
}

fn reconcile_seen<K: Eq + std::hash::Hash>(seen: &mut HashMap<K, CallbackStamp>, current: &HashSet<K>) {
    seen.retain(|key, _| current.contains(key));
}

#[cfg(test)]
fn select_candidates<K: Clone + Eq + std::hash::Hash>(
    rows: &[(K, bool, bool)],
    pending: &mut VecDeque<K>,
) -> HashSet<K> {
    select_candidates_with_budget(rows, pending, FULL_READ_BUDGET)
}

fn select_candidates_with_budget<K: Clone + Eq + std::hash::Hash>(
    rows: &[(K, bool, bool)],
    pending: &mut VecDeque<K>,
    budget: usize,
) -> HashSet<K> {
    let eligible: HashSet<_> = rows
        .iter()
        .filter(|(_, changed, controlled)| *changed && *controlled)
        .map(|(key, _, _)| key.clone())
        .collect();
    pending.retain(|key| eligible.contains(key));
    let mut queued: HashSet<_> = pending.iter().cloned().collect();
    for (key, changed, controlled) in rows {
        if *changed && *controlled && queued.insert(key.clone()) {
            pending.push_back(key.clone());
        }
    }
    let mut selected = HashSet::new();
    for _ in 0..budget {
        let Some(key) = pending.pop_front() else {
            break;
        };
        selected.insert(key);
    }
    selected
}

fn select_for_scan<K: Clone + Eq + std::hash::Hash>(
    rows: &[(K, bool, bool)],
    pending: &mut VecDeque<K>,
    kind: ScanKind<'_>,
) -> HashSet<K> {
    if matches!(kind, ScanKind::Reactive(_)) {
        return rows
            .iter()
            .filter(|(_, changed, controlled)| *changed && *controlled)
            .map(|(key, _, _)| key.clone())
            .collect();
    }
    let budget = if matches!(kind, ScanKind::Full) {
        usize::MAX
    } else {
        FULL_READ_BUDGET
    };
    select_candidates_with_budget(rows, pending, budget)
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct RegistrationKey {
    db: std::path::PathBuf,
    generation: String,
    principal: String,
    reference: String,
    native: String,
    parent: DeliveryPeer,
    completion: Option<(String, Option<String>)>,
}

fn registration_key(
    db: &std::path::Path,
    generation: &str,
    principal: &str,
    child: &TrackedChild,
) -> RegistrationKey {
    RegistrationKey {
        db: db.to_path_buf(),
        generation: generation.to_owned(),
        principal: principal.to_owned(),
        reference: child.reference.clone(),
        native: child.target.native_session_id.clone(),
        parent: child.parent.clone(),
        completion: child
            .completion
            .as_ref()
            .map(|c| (c.turn_id.clone(), c.name.clone())),
    }
}

fn scan_work<A, T>(
    selected: bool,
    controlled: bool,
    authorize: impl FnOnce() -> Option<A>,
    skip: impl FnOnce(&A) -> bool,
    running: impl FnOnce(&A) -> bool,
    read: impl FnOnce(&A) -> T,
) -> Option<(A, T)> {
    if !selected {
        return None;
    }
    let address = authorize()?;
    if skip(&address) || (controlled && running(&address)) {
        return None;
    }
    let result = read(&address);
    Some((address, result))
}

/// Terminal turns become outbox rows here. Only children with a parent are
/// tracked and nothing in a tick waits for a parent: the delivery worker
/// sends what this scan accepted.
fn scan(
    bindings: &[BoundOwner],
    seen: &mut HashMap<RegistrationKey, CallbackStamp>,
    pending: &mut VecDeque<RegistrationKey>,
    kind: ScanKind<'_>,
) -> (usize, usize) {
    let groups: Vec<_> = bindings
        .iter()
        .filter(|b| b.adapter_available)
        .filter_map(|b| {
            tracked_children(b).ok().map(|children| {
                let stamps = b.callback_stamps(
                    &children
                        .iter()
                        .filter(|child| scan_includes(kind, b, &child.target.native_session_id))
                        .map(|child| child.target.native_session_id.clone())
                        .collect::<Vec<_>>(),
                );
                (b, children, stamps)
            })
        })
        .collect();
    let tracked: usize = groups.iter().map(|(_, children, _)| children.len()).sum();
    let mut edges = std::collections::HashMap::<_, std::collections::HashMap<_, _>>::new();
    for (binding, children, _) in &groups {
        let parents = edges.entry(binding.policy.principal.0.clone()).or_default();
        for child in children {
            parents.insert(child.target.clone(), child.parent.clone());
        }
    }
    let current: HashSet<_> = groups
        .iter()
        .flat_map(|(binding, children, _)| {
            children.iter().map(|child| {
                registration_key(
                    &binding.policy.db,
                    &binding.policy.generation,
                    &binding.policy.principal.0,
                    child,
                )
            })
        })
        .collect();
    if !matches!(kind, ScanKind::Reactive(_)) {
        reconcile_seen(seen, &current);
    }
    let seen_ref = &*seen;
    let eligible: Vec<_> = groups
        .iter()
        .flat_map(|(binding, children, stamps)| {
            children.iter().map(move |child| {
                let key = registration_key(
                    &binding.policy.db,
                    &binding.policy.generation,
                    &binding.policy.principal.0,
                    child,
                );
                let changed = scan_includes(kind, binding, &child.target.native_session_id)
                    && !unchanged(seen_ref, &key, stamps.get(&child.target.native_session_id));
                (key, changed, binding.callback_control.is_some())
            })
        })
        .collect();
    let mut selected = select_for_scan(&eligible, pending, kind);
    let mut full_reads = 0usize;
    for (child_owner, children, stamps) in groups {
        let policy = &child_owner.policy;
        let Ok(authority) = ScopedAuthority::new(
            policy.db.clone(),
            policy.gate.clone(),
            policy.generation.clone(),
        ) else {
            continue;
        };
        let prefix = completion::callback_message_prefix();
        let explicit: HashSet<_> = children
            .iter()
            .filter_map(|child| {
                child
                    .completion
                    .as_ref()
                    .map(|callback| (child.reference.clone(), callback.turn_id.clone()))
            })
            .collect();
        for tracked_child in children {
            let key = registration_key(
                &policy.db,
                &policy.generation,
                &policy.principal.0,
                &tracked_child,
            );
            let included =
                scan_includes(kind, child_owner, &tracked_child.target.native_session_id);
            let selected_child = if !included {
                false
            } else if child_owner.callback_control.is_some() {
                selected.remove(&key)
            } else {
                true
            };
            let TrackedChild {
                reference,
                parent,
                target,
                completion,
            } = tracked_child;
            if cyclic(&target, &edges[&policy.principal.0]) {
                continue;
            }
            let controlled = child_owner.callback_control.is_some();
            let Some(((child, address), Ok(observation))) = scan_work(
                selected_child,
                controlled,
                || {
                    authorize_reference(
                        &child_owner.identity,
                        policy,
                        &child_owner.instance,
                        &reference,
                    )
                    .ok()
                    .map(|(child, address, _)| (child, address))
                },
                |_| {
                    !controlled
                        && completion.as_ref().is_some_and(|callback| {
                            skip_recorded_before_native_read(
                                true,
                                callback_recorded(child_owner, &reference, &callback.turn_id),
                            )
                        })
                },
                |(_, address)| child_owner.callback_running(address),
                |(child, address)| {
                    full_reads += 1;
                    let stamp = stamps
                            .get(&target.native_session_id)
                            .filter(|_| controlled && address.native_session_id == target.native_session_id)
                            .copied();
                    let previous = seen.get(&key).copied();
                    if let Some(stamp) = stamp {
                        // Preserve the prior behavior for a failed native read.
                        seen.insert(key.clone(), CallbackStamp::settled(stamp));
                    }
                    let observation = child_owner.callback_turns(
                        address,
                        child,
                        completion
                            .as_ref()
                            .map(|callback| callback.turn_id.as_str()),
                    );
                    if let (Some(stamp), Ok(observed)) = (stamp, &observation) {
                        seen.insert(key.clone(), callback_stamp(previous, stamp, observed.index_enrichment));
                    }
                    observation
                },
            ) else {
                continue;
            };
            // A claude.ai parent is addressed by its own sender. Every other
            // parent is addressed by the binding that will deliver to it.
            let parent_ref = if is_claude_web(&parent) {
                SessionRef(format!("claude-web:{}", parent.native_session_id))
            } else {
                SessionRef(format!(
                    "callback-parent:{}:{}:{}",
                    parent.harness, parent.host_id, parent.native_session_id
                ))
            };
            let wanted = observation.turns.into_iter().filter(|turn| {
                !(completion.as_ref().is_some_and(|callback| {
                    callback.turn_id != turn.enrolled_turn || turn.status == "needs_input"
                }) || (completion.is_none()
                    && explicit.contains(&(reference.clone(), turn.enrolled_turn.clone()))))
            });
            for turn in reportable(wanted, is_claude_web(&parent)) {
                let body = if is_claude_web(&parent) {
                    let name = completion
                        .as_ref()
                        .and_then(|item| item.name.as_deref())
                        .or(turn.title.as_deref())
                        .unwrap_or("session");
                    cloud_message(&target.harness, name, &address.native_session_id, &turn)
                } else if turn.failure.is_some() || turn.status == "retrying" {
                    format!(
                        "[Herder] Child {} {}",
                        child.0,
                        cloud_message(
                            &target.harness,
                            "session",
                            &address.native_session_id,
                            &turn,
                        )
                    )
                } else {
                    render(
                        &child.0,
                        &address.native_session_id,
                        turn.title.as_deref(),
                        &turn.status,
                        turn.last_assistant.as_deref(),
                        turn.cause.as_deref(),
                    )
                };
                let event = ChildCompletion {
                    event_id: turn.turn_id.clone(),
                    child: child.clone(),
                    parent: Some(parent_ref.clone()),
                    confirmed: true,
                    parent_stopped: false,
                };
                // The row exists before any send. A rediscovered turn finds it
                // and changes nothing.
                let _ = authority.callback_store(|writer| {
                    let mut core = CompletionCore::new(writer, now);
                    core.accept_payload(
                        &event,
                        json!({
                            "message": format!("{prefix}{body}"),
                            "parent_peer": parent,
                            "title": turn.title,
                        }),
                    )
                });
            }
        }
    }
    (tracked, full_reads)
}

/// One attempt for one leased row.
fn send_callback(
    bindings: &[BoundOwner],
    item: &OutboxItem,
    runtime: &tokio::runtime::Handle,
) -> Result<Option<Value>, ParentSinkError> {
    if let Some(session) = cloud_wait_session(&item.parent.0) {
        let sender = herder::application::browser_chat_parent::CloudCallbackSender::default();
        if item.payload["kind"] == "explicit_cloud_delivery" {
            let message = item.payload["message"]
                .as_str()
                .ok_or(ParentSinkError::unknown("invalid_callback"))?;
            return match sender.send_explicit(session, message, &item.request_key) {
                Err(error) if error.code == "cloud_session_not_found" => {
                    Ok(Some(json!({"outcome":"cloud_session_not_found"})))
                }
                result => result.map(Some),
            };
        }
        return ClaudeWebParent {
            session_id: session,
            sender: &sender,
        }
        .send(item);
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

/// Leased rows are sent here, apart from the scan. The delivery key is stable,
/// so a retry after a lost answer meets the stored intent of that key instead
/// of a second submit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CallbackRetryAdmission {
    Allow,
    ReadHolds,
    Deny,
}

fn callback_retry_admission(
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

fn deliver_pending(bindings: &[BoundOwner], runtime: &tokio::runtime::Handle) -> usize {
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
            |line| eprintln!("{line}"),
        );
    }
    sent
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
    value.remove("action");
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
        let request = match herder::mcp::catalog::dispatch("session_register", arguments) {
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

enum CallbackWake {
    Full,
    Dirty(DirtySession),
}

async fn watch_opencode_events(
    instance: InstanceRef,
    connection: herder::adapters::opencode::connection::OpenCodeConnection,
    wake: tokio::sync::mpsc::UnboundedSender<CallbackWake>,
) {
    let mut backoff = Duration::from_secs(1);
    loop {
        match connection.subscribe_events().await {
            Ok(mut response) => {
                if wake.send(CallbackWake::Full).is_err() {
                    return;
                }
                let mut buffer = Vec::new();
                while let Ok(Some(chunk)) = response.chunk().await {
                    backoff = Duration::from_secs(1);
                    for event in sse_events(&mut buffer, &chunk) {
                        if let Some(session) = opencode_terminal_session(&event)
                            && wake
                                .send(CallbackWake::Dirty((instance.clone(), session.to_owned())))
                                .is_err()
                        {
                            return;
                        }
                    }
                }
            }
            Err(error) => eprintln!(
                "OpenCode callback event stream unavailable instance={} cause={error}",
                instance.instance_id
            ),
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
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
    // Claude Web enrollments the local daemon spooled on this host.
    let spool_bindings = bindings.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(owners) = spool_bindings.upgrade() else {
                break;
            };
            ingest_spool(&owners).await;
        }
    });
    let (wake_tx, mut wake_rx) = tokio::sync::mpsc::unbounded_channel();
    if let Some(owners) = bindings.upgrade() {
        let mut instances = HashSet::new();
        for owner in owners.iter().filter(|owner| owner.adapter_available) {
            let Some(connection) = owner.callback_events.clone() else {
                continue;
            };
            if instances.insert(owner.instance.clone()) {
                tokio::spawn(watch_opencode_events(
                    owner.instance.clone(),
                    connection,
                    wake_tx.clone(),
                ));
            }
        }
    }
    let scan_bindings = bindings.clone();
    let seen = std::sync::Arc::new(std::sync::Mutex::new((HashMap::new(), VecDeque::new())));
    let mut tick = 0u32;
    tokio::spawn(async move {
        // Timer-only owners have no watcher clone, so retain the sender here.
        let _wake_guard = wake_tx;
        let mut legacy = tokio::time::interval(Duration::from_secs(2));
        let mut fallback = tokio::time::interval(Duration::from_secs(5 * 60));
        loop {
            let kind = tokio::select! {
                _ = legacy.tick() => ScanKind::Legacy,
                _ = fallback.tick() => ScanKind::Full,
                wake = wake_rx.recv() => match wake {
                    Some(CallbackWake::Full) => ScanKind::Full,
                    Some(CallbackWake::Dirty(first)) => {
                        let mut dirty = DirtySessions::default();
                        dirty.mark(&first.0, &first.1);
                        let mut force_full = false;
                        while let Ok(wake) = wake_rx.try_recv() {
                            match wake {
                                CallbackWake::Full => force_full = true,
                                CallbackWake::Dirty((instance, session)) => {
                                    dirty.mark(&instance, &session)
                                }
                            }
                        }
                        let dirty = dirty.take();
                        // The set must live through the synchronous scan below.
                        let Some(owners) = scan_bindings.upgrade() else { break };
                        let seen = seen.clone();
                        let result = tokio::task::spawn_blocking(move || {
                            let started = std::time::Instant::now();
                            let Ok(mut seen) = seen.lock() else {
                                return (0usize, 0usize, Duration::ZERO);
                            };
                            let (seen, cursor) = &mut *seen;
                            let kind = if force_full {
                                ScanKind::Full
                            } else {
                                ScanKind::Reactive(&dirty)
                            };
                            let (tracked, full_reads) = scan(&owners, seen, cursor, kind);
                            (tracked, full_reads, started.elapsed())
                        }).await;
                        if let Ok((tracked, full_reads, elapsed)) = result
                            && tracked > 0
                        {
                            eprintln!(
                                "parent callback event: children={tracked} thread_reads={full_reads} elapsed_ms={}",
                                elapsed.as_millis()
                            );
                        }
                        continue;
                    }
                    None => break,
                },
            };
            let Some(owners) = scan_bindings.upgrade() else {
                break;
            };
            let seen = seen.clone();
            tick += 1;
            let Ok((tracked, full_reads, elapsed)) = tokio::task::spawn_blocking(move || {
                let started = std::time::Instant::now();
                let Ok(mut seen) = seen.lock() else {
                    return (0usize, 0usize, Duration::ZERO);
                };
                let (seen, cursor) = &mut *seen;
                let (tracked, full_reads) = scan(&owners, seen, cursor, kind);
                (tracked, full_reads, started.elapsed())
            })
            .await
            else {
                continue;
            };
            // Half a minute per line, plus every tick that read a thread or
            // ran long: a slow scan starves the owner's other reads.
            if tracked > 0
                && (elapsed >= Duration::from_millis(500)
                    || full_reads > 0
                    || tick.is_multiple_of(15))
            {
                eprintln!(
                    "parent callback scan: children={tracked} thread_reads={full_reads} elapsed_ms={}",
                    elapsed.as_millis()
                );
            }
        }
    });
    let delivery_bindings = bindings;
    let runtime = tokio::runtime::Handle::current();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(owners) = delivery_bindings.upgrade() else {
                break;
            };
            let runtime = runtime.clone();
            let _ = tokio::task::spawn_blocking(move || deliver_pending(&owners, &runtime)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_stamp_limits_revision_retries_and_resets_on_a_new_native_stamp() {
        use IndexEnrichment::{Applied, RevisionConflict, Unavailable};
        let stamp = |native, conflicts, pending| CallbackStamp {
            native,
            revision_conflicts: conflicts,
            retry_pending: pending,
        };
        for (previous, native, outcome, expected) in [
            (None, 7, RevisionConflict, stamp(7, 1, true)),
            (Some(stamp(7, 0, false)), 7, RevisionConflict, stamp(7, 1, true)),
            (Some(stamp(7, 1, true)), 7, RevisionConflict, stamp(7, 2, true)),
            (Some(stamp(7, 2, true)), 7, RevisionConflict, stamp(7, 3, false)),
            (Some(stamp(7, 3, false)), 7, RevisionConflict, stamp(7, 4, false)),
            (Some(stamp(7, u8::MAX, false)), 7, RevisionConflict, stamp(7, u8::MAX, false)),
            (Some(stamp(7, 3, false)), 8, RevisionConflict, stamp(8, 1, true)),
            (Some(stamp(7, 1, true)), 7, Applied, stamp(7, 0, false)),
            (Some(stamp(7, 2, true)), 7, Unavailable, stamp(7, 0, false)),
            (None, 7, Applied, stamp(7, 0, false)),
            (None, 7, Unavailable, stamp(7, 0, false)),
        ] {
            let actual = callback_stamp(previous, native, outcome);
            assert_eq!(actual, expected, "previous={previous:?}, native={native}, outcome={outcome:?}");
            let seen = HashMap::from([("child", actual)]);
            assert_eq!(unchanged(&seen, &"child", Some(&native)), !expected.retry_pending);
            assert!(!unchanged(&seen, &"child", Some(&(native + 1))));
            assert!(!unchanged(&seen, &"other", Some(&native)));
            assert!(!unchanged(&seen, &"child", None));
        }
    }

    #[test]
    fn callback_retry_admission_table() {
        use CallbackRetryAdmission::{Allow, Deny, ReadHolds};
        let cases = [
            (None, None, Allow),
            (Some(""), None, Allow),
            (Some("callback_delivery_failure"), None, Allow),
            (Some("Explicit_cloud_delivery"), None, Allow),
            (Some("explicit_cloud_delivery"), None, ReadHolds),
            (Some("explicit_cloud_delivery"), Some(Ok(true)), Allow),
            (Some("explicit_cloud_delivery"), Some(Ok(false)), Deny),
            (Some("explicit_cloud_delivery"), Some(Err(())), Deny),
            (Some("ordinary"), Some(Ok(false)), Allow),
            (Some("ordinary"), Some(Err(())), Allow),
        ];
        for (kind, hold_clear, expected) in cases {
            assert_eq!(
                callback_retry_admission(kind, hold_clear),
                expected,
                "kind={kind:?}, hold_clear={hold_clear:?}",
            );
        }
    }

    use std::cell::Cell;

    #[test]
    fn terminal_opencode_event_selects_its_session() {
        for kind in [
            "session.execution.succeeded",
            "session.execution.failed",
            "session.execution.interrupted",
        ] {
            assert_eq!(
                opencode_terminal_session(&json!({
                    "type": kind,
                    "data": {"sessionID": "ses_child"}
                })),
                Some("ses_child")
            );
        }
        assert_eq!(
            opencode_terminal_session(&json!({
                "type": "session.step.ended",
                "data": {"sessionID": "ses_child"}
            })),
            None
        );
    }

    #[test]
    fn dirty_sessions_are_coalesced_until_taken() {
        let mut dirty = DirtySessions::default();
        let instance = InstanceRef {
            node: herder::domain::address::NodeRef("node".into()),
            instance_id: "instance".into(),
        };
        dirty.mark(&instance, "ses_child");
        dirty.mark(&instance, "ses_child");
        dirty.mark(&instance, "ses_other");

        assert_eq!(dirty.take().len(), 2);
        assert!(dirty.take().is_empty());
    }

    #[test]
    fn fragmented_sse_frames_are_parsed_once() {
        let mut buffer = Vec::new();
        assert!(
            sse_events(
                &mut buffer,
                b"event: message\r\ndata: {\"type\":\"session.execution."
            )
            .is_empty()
        );
        let events = sse_events(
            &mut buffer,
            b"succeeded\",\"data\":{\"sessionID\":\"ses_child\"}}\r\n\r\n",
        );
        assert_eq!(events.len(), 1);
        assert_eq!(opencode_terminal_session(&events[0]), Some("ses_child"));
        assert!(buffer.is_empty());
    }
    // BEGIN shared causal fixture: also run unchanged on the extracted parent scan.
    fn causal_scan(changed: &[bool]) -> (usize, usize, usize) {
        let auth = Cell::new(0);
        let control = Cell::new(0);
        let reads = Cell::new(0);
        for (index, changed) in changed.iter().copied().enumerate() {
            let _ = scan_work(
                changed && index < FULL_READ_BUDGET,
                true,
                || {
                    auth.set(auth.get() + 1);
                    Some(())
                },
                |_| !changed,
                |_| {
                    control.set(control.get() + 1);
                    false
                },
                |_| reads.set(reads.get() + 1),
            );
        }
        (auth.get(), control.get(), reads.get())
    }
    #[test]
    fn causal_unchanged_rows_do_no_authorization_or_control_work() {
        assert_eq!(causal_scan(&[false; 20]), (0, 0, 0));
    }
    #[test]
    fn causal_changed_rows_never_exceed_control_budget() {
        assert_eq!(causal_scan(&[true; 20]), (8, 8, 8));
    }
    // END shared causal fixture.
    #[test]
    fn removed_registration_readded_with_same_stamp_is_read_again() {
        let mut seen = HashMap::from([("child", CallbackStamp::settled(7))]);
        reconcile_seen(&mut seen, &HashSet::new());
        reconcile_seen(&mut seen, &HashSet::from(["child"]));
        let rows = [("child", !unchanged(&seen, &"child", Some(&7)), true)];
        let selected = select_candidates(&rows, &mut VecDeque::new());
        let auth = Cell::new(0);
        let reads = Cell::new(0);
        let _ = scan_work(
            selected.contains("child"),
            true,
            || {
                auth.set(auth.get() + 1);
                Some(())
            },
            |_| false,
            |_| false,
            |_| reads.set(reads.get() + 1),
        );
        assert_eq!((auth.get(), reads.get()), (1, 1));
    }

    #[test]
    fn pending_registration_that_becomes_unchanged_is_removed() {
        let mut pending = VecDeque::new();
        let rows: Vec<_> = (0..9).map(|i| (i, true, true)).collect();
        select_candidates(&rows, &mut pending);
        assert_eq!(pending.front(), Some(&8));
        let rows: Vec<_> = (0..9).map(|i| (i, i != 8, true)).collect();
        assert!(!select_candidates(&rows, &mut pending).contains(&8));
        assert!(!pending.contains(&8));
    }

    #[test]
    fn controlled_scan_bounds_actual_work_and_eventually_visits_every_row() {
        let rows: Vec<_> = (0..21).map(|id| (id, true, true)).collect();
        let mut pending = VecDeque::new();
        let mut visited = HashSet::new();
        for _ in 0..3 {
            let selected = select_candidates(&rows, &mut pending);
            assert!(selected.len() <= FULL_READ_BUDGET);
            visited.extend(selected);
        }
        assert_eq!(visited.len(), rows.len());
    }

    #[test]
    fn fallback_scan_visits_every_changed_row_in_one_pass() {
        let rows: Vec<_> = (0..21).map(|id| (id, true, true)).collect();
        assert_eq!(
            select_candidates_with_budget(&rows, &mut VecDeque::new(), usize::MAX).len(),
            rows.len()
        );
    }

    #[test]
    fn reactive_scan_does_not_reorder_legacy_pending_children() {
        let dirty = HashSet::new();
        let mut pending = VecDeque::from([9, 10]);
        let selected =
            select_for_scan(&[(1, true, true)], &mut pending, ScanKind::Reactive(&dirty));

        assert_eq!(selected, HashSet::from([1]));
        assert_eq!(pending, VecDeque::from([9, 10]));
    }

    #[test]
    fn registration_keys_distinguish_same_child_parent_and_completion() {
        let parent = DeliveryPeer {
            host_id: "host".into(),
            harness: "codex".into(),
            native_session_id: "parent-a".into(),
        };
        let mut row = TrackedChild {
            reference: "ref".into(),
            target: DeliveryPeer {
                native_session_id: "native".into(),
                ..parent.clone()
            },
            parent: parent.clone(),
            completion: None,
        };
        let key = |row: &TrackedChild| {
            registration_key(std::path::Path::new("db"), "generation", "owner", row)
        };
        let base = key(&row);
        row.parent.native_session_id = "parent-b".into();
        let other = key(&row);
        row.parent = parent.clone();
        row.completion = Some(CloudCompletion {
            sender: parent,
            turn_id: "turn".into(),
            name: None,
        });
        let explicit = key(&row);
        let seen = HashMap::from([(base.clone(), CallbackStamp::settled(7))]);
        assert!(unchanged(&seen, &base, Some(&7)));
        assert!(!unchanged(&seen, &other, Some(&7)));
        assert!(!unchanged(&seen, &explicit, Some(&7)));
        let selected = select_candidates(
            &[(other, true, true), (explicit, true, true)],
            &mut VecDeque::new(),
        );
        assert_eq!(selected.len(), 2);
    }

    #[test]
    fn running_or_unauthorized_work_never_counts_as_a_full_read() {
        let reads = Cell::new(0);
        assert!(
            scan_work::<(), ()>(
                true,
                true,
                || None,
                |_| false,
                |_| false,
                |_| reads.set(reads.get() + 1)
            )
            .is_none()
        );
        assert!(
            scan_work(
                true,
                true,
                || Some(()),
                |_| false,
                |_| true,
                |_| reads.set(reads.get() + 1)
            )
            .is_none()
        );
        assert_eq!(reads.get(), 0);
    }
    #[test]
    fn pending_queue_drops_removed_rows_and_moves_failed_rows_behind_waiters() {
        let rows: Vec<_> = (0..20).map(|i| (i, true, true)).collect();
        let mut pending = VecDeque::new();
        let first = select_candidates(&rows, &mut pending);
        assert!(first.contains(&0));
        // Simulate denied, invalid and cyclic rows: none completes a read.
        for id in first {
            let _ = scan_work::<(), ()>(
                true,
                true,
                || if id % 2 == 0 { None } else { Some(()) },
                |_| false,
                |_| true,
                |_| (),
            );
        }
        let next: Vec<_> = rows.into_iter().filter(|(id, _, _)| *id != 8).collect();
        let second = select_candidates(&next, &mut pending);
        assert!(!second.contains(&8));
        assert!(second.contains(&9));
        assert!(!second.contains(&0));
    }

    #[test]
    fn uncontrolled_adapters_do_not_share_the_controlled_budget() {
        let reads = Cell::new(0);
        for _ in 0..16 {
            let _ = scan_work(
                true,
                false,
                || Some(()),
                |_| false,
                |_| panic!("control called"),
                |_| reads.set(reads.get() + 1),
            );
        }
        assert_eq!(reads.get(), 16);
    }

    #[test]
    fn pending_registration_survives_reorder_and_new_arrivals() {
        let mut pending = VecDeque::new();
        let first: Vec<_> = (0..16).map(|i| (i, true, true)).collect();
        assert!(!select_candidates(&first, &mut pending).contains(&8));
        let second: Vec<_> = (8..24).map(|i| (i, true, true)).collect();
        assert!(select_candidates(&second, &mut pending).contains(&8));
    }
    #[test]
    fn a_thread_without_a_stamp_is_always_read_and_a_known_stamp_is_read_once() {
        let child = SessionRef("session:child".into());
        let mut seen = HashMap::new();
        // No index row: the only safe choice is the full read.
        assert!(!unchanged(&seen, &child, None));
        assert!(!unchanged(&seen, &child, Some(&7)));
        seen.insert(child.clone(), CallbackStamp::settled(7));
        assert!(unchanged(&seen, &child, Some(&7)));
        assert!(!unchanged(&seen, &child, Some(&8)));
        assert!(!unchanged(
            &seen,
            &SessionRef("session:other".into()),
            Some(&7)
        ));
    }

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
        let request = herder::mcp::catalog::dispatch("session_register", arguments)
            .expect("register request");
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
