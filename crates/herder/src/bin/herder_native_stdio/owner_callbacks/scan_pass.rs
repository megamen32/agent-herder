use std::sync::Arc;
use super::*;

#[derive(Clone, Hash, PartialEq, Eq)]
pub(super) struct RegistrationKey {
    pub(super) db: std::path::PathBuf,
    pub(super) generation: String,
    pub(super) principal: String,
    pub(super) reference: String,
    pub(super) native: String,
    pub(super) parent: DeliveryPeer,
    pub(super) completion: Option<(String, Option<String>)>,
}

pub(super) fn registration_key(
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

pub(super) fn scan_work<A, T>(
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
pub(super) fn scan(
    bindings: &[Arc<BoundOwner>],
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
    // Children that are scanned by thread reads take turns: a pass reads at most `PASS_BUDGET` of them.
    let polled_total: usize = groups.iter().filter(|(owner, _, _)| read_backoff::polled(owner)).map(|(_, children, _)| children.len()).sum();
    let window_start = read_backoff::begin_pass(polled_total);
    let mut polled_index = 0usize;
    for (child_owner, children, stamps) in groups.into_iter().take_while(|_| !stopping::requested()) {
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
        for tracked_child in stopping::until_stopped(children, stopping::requested) {
            let key = registration_key(&policy.db, &policy.generation, &policy.principal.0, &tracked_child);
            let included =
                scan_includes(kind, child_owner, &tracked_child.target.native_session_id);
            let in_turn = !read_backoff::polled(child_owner) || {
                let index = polled_index;
                polled_index += 1;
                read_backoff::in_turn(index, polled_total, window_start, read_backoff::PASS_BUDGET)
            };
            // After a restart the pauses are gone: a child whose callback for its turn is already recorded starts settled.
            if read_backoff::polled(child_owner) && read_backoff::starts_settled(None, completion_recorded(child_owner, &tracked_child)) && !read_backoff::has_entry(&key) {
                read_backoff::settle(&key, read_backoff::Read::Settled, now());
            }
            let backed_off = read_backoff::polled(child_owner) && (!in_turn || !read_backoff::is_due(&key, now(), || read_store(&child_owner.policy).ok().and_then(|db| read_backoff::last_send_ms(&db, &policy.principal.0, &tracked_child.reference))));
            let selected_child = included && !backed_off && read_backoff::pass_has_room(full_reads) && (!matches!(kind, ScanKind::InputPolling) || tracked_child.completion.is_some())
                && (child_owner.callback_control.is_none() || selected.remove(&key));
            let TrackedChild { reference, parent, target, completion } = tracked_child;
            if cyclic(&target, &edges[&policy.principal.0]) {
                continue;
            }
            // One readiness callback per continued run; interim turns stay quiet.
            let gate = readiness::gate(child_owner, &reference, &parent);
            readiness::emit(child_owner, &authority, &reference, &target.native_session_id, &parent, &gate);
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
                    if read_backoff::polled(child_owner) {
                        let recorded: Vec<bool> = observation.as_ref().map(|seen| seen.turns.iter().map(|turn| callback_recorded(child_owner, &reference, &turn.turn_id)).collect()).unwrap_or_default();
                        read_backoff::settle(&key, read_backoff::read_kind(observation.is_ok(), completion.is_some(), &recorded), now());
                    }
                    if let (Some(stamp), Ok(observed)) = (stamp, &observation) {
                        seen.insert(key.clone(), callback_stamp(previous, stamp, observed.index_enrichment));
                    } else if let (Some(stamp), Err("observation_busy")) = (stamp, &observation) {
                        seen.insert(key.clone(), busy_stamp(previous, stamp));
                    }
                    observation
                },
            ) else {
                continue;
            };
            let wanted = observation.turns.into_iter().filter(|turn| {
                gate.admits(turn, completion.as_ref(), &explicit, &reference)
            });
            for turn in reportable(wanted, gate.cloud) {
                let body = if gate.cloud {
                    let name = completion
                        .as_ref()
                        .and_then(|item| item.name.as_deref())
                        .or(turn.title.as_deref())
                        .unwrap_or("session");
                    readiness::cloud_message(&target.harness, name, &address.native_session_id, &turn)
                } else if turn.failure.is_some() || turn.status == "retrying" {
                    format!(
                        "[Herder] Child {} {}",
                        child.0,
                        readiness::cloud_message(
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
                    parent: Some(gate.parent_ref.clone()),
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

/// Whether the callback registered for this child's turn is recorded in the outbox already.
fn completion_recorded(owner: &BoundOwner, child: &TrackedChild) -> bool {
    child.completion.as_ref().is_some_and(|callback| callback_recorded(owner, &child.reference, &callback.turn_id))
}
