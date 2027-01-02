use super::*;
use super::super::owner_callback_turns::ObservedTurn;
use std::sync::Arc;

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

/// All registration metadata is used for cycle checks, but only pending
/// candidates enter the bounded work queue. No native read happens here.
#[derive(Default)]
pub(super) struct ScanState {
    seen: HashMap<RegistrationKey, CallbackStamp>,
    pending: VecDeque<RegistrationKey>,
    busy: HashSet<usize>,
    streak: HashMap<usize, u8>,
    /// Children an end-of-turn event named, with the follow-up reads made.
    follow: HashMap<RegistrationKey, u8>,
    /// Event generation for each registration; stale reads must not settle a newer event.
    event_generation: HashMap<RegistrationKey, u64>,
    legacy_admissions: HashMap<RegistrationKey, LegacyAdmission>,
}
#[cfg(test)]
impl ScanState {
    pub(super) fn busy_count(&self)->usize { self.busy.len() }
    pub(super) fn owner_busy(&self,owner:usize)->bool { self.busy.contains(&owner) }
    pub(super) fn queued(&self,key:&RegistrationKey)->bool { self.pending.contains(key) }
}

struct Work {
    owner: usize,
    key: RegistrationKey,
    child: TrackedChild,
    native: bool,
    legacy_admission: Option<LegacyAdmission>,
    stamp: Option<i64>,
    sent: Option<u64>,
    previous: Option<CallbackStamp>,
    explicit: std::sync::Arc<HashSet<(String,String)>>,
    /// Read for an end-of-turn event or its follow-up.
    event: bool,
    event_generation: Option<u64>,
}

#[derive(Default)]
pub(super) struct ScanPlan {
    pub(super) registered: usize,
    pub(super) pending: usize,
    work: Vec<Work>,
}
impl ScanPlan {
    pub(super) fn scheduled_reads(&self) -> usize {
        self.work.iter().filter(|work| work.native).count()
    }
}

struct ObservedChild {
    key: RegistrationKey,
    child: TrackedChild,
    stamp: Option<i64>,
    recorded: bool,
    readiness: bool,
    sent: Option<u64>,
    backoff: Option<(u32,u64)>,
}
struct ObservedOwner {
    index: usize,
    instance: InstanceRef,
    event_feed: bool,
    callback_inputs: bool,
    controlled: bool,
    children: Vec<ObservedChild>,
}

/// Thin I/O boundary: collect receipts, registration, index and backoff
/// observations. The entire queue/cycle/eligibility decision is below.
fn observe_scan(bindings: &[std::sync::Arc<BoundOwner>], kind: ScanKind<'_>, queued: &HashSet<RegistrationKey>) -> Vec<ObservedOwner> {
    bindings.iter().enumerate().filter(|(_,b)| b.adapter_available)
        .filter_map(|(index,b)| {
            let children=tracked_children(b).ok()?;
            let evidence=evidence::Evidence::load(b,&children).unwrap_or_default();
            let keyed:Vec<_>=children.into_iter().map(|child| {
                let key=registration_key(&b.policy.db,&b.policy.generation,&b.policy.principal.0,&child);
                (key,child)
            }).collect();
            let event_feed=b.callback_events.is_some();
            let callback_inputs=profiles::profile(&b.harness).callback_inputs;
            // Scope the index observation to the same timer/event and queued
            // registrations as before. Eligibility itself is decided below.
            let stamp_ids=keyed.iter().filter(|(key,child)|queued.contains(key)
                    ||scan_includes(kind,&b.instance,event_feed,callback_inputs,&child.target.native_session_id))
                .map(|(_,child)|child.target.native_session_id.clone()).collect::<Vec<_>>();
            let stamps=b.callback_stamps(&stamp_ids);
            let keys=keyed.iter().map(|(key,_)|key.clone()).collect();
            let backoff=read_backoff::entries(&keys);
            let children=keyed.into_iter().map(|(key,child)| ObservedChild {
                stamp:stamps.get(&child.target.native_session_id).copied(),
                recorded:evidence.recorded(&child),
                readiness:evidence.readiness(&child.reference),
                sent:evidence.last_send(&child.reference),
                backoff:backoff.get(&key).copied(),
                key,child,
            }).collect();
            Some(ObservedOwner {
                index,instance:b.instance.clone(),event_feed,callback_inputs,
                controlled:b.callback_control.is_some(),children,
            })
        }).collect()
}

#[cfg(test)]
fn plan_scan(bindings:&[std::sync::Arc<BoundOwner>],state:&mut ScanState,kind:ScanKind<'_>) -> ScanPlan {
    if stopping::requested() { return ScanPlan::default(); }
    let at=now();
    let queued=state.pending.iter().cloned().collect();
    let observed=observe_scan(bindings,kind,&queued);
    if stopping::requested() { return ScanPlan::default(); }
    plan_observed(observed,state,kind,at)
}

/// Snapshot selection state briefly, then release it while the ledger/index
/// observations run. Completion of an already-running worker can always
/// update the queue; the pure plan then uses the latest selection state.
fn plan_shared_with(
    state:&std::sync::Mutex<ScanState>,kind:ScanKind<'_>,at:u64,
    observe:impl FnOnce(&HashSet<RegistrationKey>)->Vec<ObservedOwner>,
    stopped:impl Fn()->bool,
)->ScanPlan {
    if stopped() { return ScanPlan::default(); }
    let queued=match state.lock() {
        Ok(state)=>state.pending.iter().cloned().collect(),
        Err(_)=>return ScanPlan::default(),
    };
    let observed=observe(&queued);
    if stopped() { return ScanPlan::default(); }
    state.lock().map(|mut state|plan_observed(observed,&mut state,kind,at)).unwrap_or_default()
}

pub(super) fn plan_scan_shared(bindings:&[std::sync::Arc<BoundOwner>],state:&std::sync::Mutex<ScanState>,kind:ScanKind<'_>)->ScanPlan {
    let at=now();
    plan_shared_with(state,kind,at,|queued|observe_scan(bindings,kind,queued),stopping::requested)
}

/// Pure scan transition: only observed values, queue state and an explicit
/// clock sample. No authority, connection, process, or global backoff access.
fn plan_observed(
    groups: Vec<ObservedOwner>,state:&mut ScanState,kind:ScanKind<'_>,at:u64,
) -> ScanPlan {
    let queued:HashSet<_>=state.pending.iter().cloned().collect();
    let registered=groups.iter().map(|owner|owner.children.len()).sum();
    let mut edges=HashMap::<_,HashMap<_,_>>::new();
    let mut current=HashSet::new();
    for owner in &groups {
        for row in &owner.children {
            edges.entry(row.key.principal.clone()).or_default()
                .insert(row.child.target.clone(),row.child.parent.clone());
            current.insert(row.key.clone());
        }
    }
    if !matches!(kind,ScanKind::Reactive(_)) {
        reconcile_seen(&mut state.seen,&current);
        state.follow.retain(|key,_|current.contains(key));
        state.event_generation.retain(|key,_|current.contains(key));
        // An unavailable inventory is not evidence that a registration vanished.
        let observed: HashSet<_> = groups.iter().map(|owner| &owner.instance).collect();
        state.legacy_admissions.retain(|key, retry| {
            current.contains(key) || !observed.contains(&retry.instance)
        });
    }
    let mut rows=Vec::new();
    let mut work=HashMap::new();
    for owner in groups {
        let explicit=std::sync::Arc::new(owner.children.iter().filter_map(|row| {
            row.child.completion.as_ref().map(|callback|(row.child.reference.clone(),callback.turn_id.clone()))
        }).collect::<HashSet<_>>());
        for row in owner.children {
            let ObservedChild{key,child,stamp,recorded,readiness,sent,backoff}=row;
            if cyclic(&child.target,&edges[&key.principal]) { continue; }
            let stamp=stamp.filter(|_|owner.controlled);
            let included=scan_includes(kind,&owner.instance,owner.event_feed,owner.callback_inputs,&child.target.native_session_id);
            if included && matches!(kind,ScanKind::Reactive(_)) {
                state.follow.entry(key.clone()).or_insert(0);
                let generation = state.event_generation.entry(key.clone()).or_insert(0);
                *generation = generation.saturating_add(1);
            }
            let event=state.follow.contains_key(&key);
            let event_generation = event.then(|| state.event_generation.get(&key).copied()).flatten();
            let facts=schedule::Facts {
                included:included && (!matches!(kind,ScanKind::InputPolling)||child.completion.is_some()),
                queued:queued.contains(&key),
                explicit:child.completion.is_some(),recorded,controlled:owner.controlled,
                changed:!unchanged(&state.seen,&key,stamp.as_ref()),
                // Callback-input owners use age-based pacing; other owners keep today's rule.
                due:turn_end::due_now(if owner.callback_inputs && child.completion.is_none() {
                    read_backoff::legacy_chat_due(backoff,at,sent)
                } else if owner.callback_inputs {
                    read_backoff::due_by_age(backoff,at,sent)
                } else {
                    read_backoff::due_or_sent(backoff,at,||sent)
                },event),
                readiness,new_send:read_backoff::sent_after(backoff,sent)||event,
            };
            let legacy_admission = state.legacy_admissions.get(&key).cloned();
            let choice = if let Some(retry) = &legacy_admission {
                // Retry the exact outcome, not the browser read; the silent watch's
                // cutoff and the source's recent-history window no longer apply.
                (at >= retry.retry_at).then_some(schedule::Choice { native: false, urgent: false })
            } else {
                schedule::choose(facts)
            };
            let Some(choice) = choice else { continue; };
            let event=event&&choice.native;
            if !event && legacy_admission.is_none() { state.follow.remove(&key); }
            rows.push((key.clone(),owner.index,choice.urgent));
            work.insert(key.clone(),Work {
                owner:owner.index,previous:state.seen.get(&key).copied(),key,child,
                native:choice.native,legacy_admission,stamp,sent,explicit:explicit.clone(),event,
                event_generation,
            });
        }
    }
    let pending=rows.len();
    let free=read_backoff::PASS_BUDGET.saturating_sub(state.busy.len());
    let selected=schedule::schedule(&rows,&mut state.pending,&state.busy,&mut state.streak,free);
    let work=selected.into_iter().filter_map(|key| {
        let job=work.remove(&key)?;
        state.busy.insert(job.owner);
        Some(job)
    }).collect();
    ScanPlan{registered,pending,work}
}

/// Observed terminal turns whose outbox write still needs a local retry.
#[derive(Clone)]
struct LegacyAdmission {
    turns: Arc<Vec<ObservedTurn>>,
    instance: InstanceRef,
    child: herder::domain::address::SessionRef,
    native_id: String,
    observed_at: u64,
    running: bool,
    sent: Option<u64>,
    retry_at: u64,
}

#[derive(Default)]
struct WorkResult {
    reads: usize,
    stamp: Option<CallbackStamp>,
    retry: bool,
    legacy_admission: Option<LegacyAdmission>,
    /// The read still saw the newest turn open.
    open: bool,
}

type AdmissionResult = Result<Result<completion::Admission, completion::OutboxError>, &'static str>;

fn admission_needs_retry(admission: &AdmissionResult) -> bool {
    // Only a local store failure is retried at the discovery edge. A
    // duplicate/conflict/invalid admission is not another send attempt.
    matches!(admission,Err(_) | Ok(Err(completion::OutboxError::StoreUnavailable|completion::OutboxError::InvalidRecord)))
}

enum AdmissionTransition {
    Retry(LegacyAdmission),
    Settle(read_backoff::Read),
}

/// Interpret the results of one retry. A gate veto means the turn is no
/// longer eligible; only unresolved writes retain their exact outcome.
fn after_admission_retry(
    mut retry: LegacyAdmission,
    attempts: Vec<(ObservedTurn, Option<AdmissionResult>)>,
) -> AdmissionTransition {
    let pending: Vec<_> = attempts.into_iter().filter_map(|(turn, attempt)| {
        attempt.as_ref().is_some_and(admission_needs_retry).then_some(turn)
    }).collect();
    if pending.is_empty() {
        AdmissionTransition::Settle(read_backoff::legacy_chat_read(retry.running, true))
    } else {
        retry.turns = Arc::new(pending);
        AdmissionTransition::Retry(retry)
    }
}

/// Admit an observed turn; only the durable outbox may deliver it.
fn admit_turn(
    authority: &ScopedAuthority,
    gate: &readiness::Gate,
    registration: &TrackedChild,
    child: &herder::domain::address::SessionRef,
    native_id: &str,
    turn: &ObservedTurn,
) -> AdmissionResult {
    let TrackedChild { target, parent, completion, .. } = registration;
    let prefix = completion::callback_message_prefix();
    let body = if gate.cloud {
        let name = completion
            .as_ref()
            .and_then(|item| item.name.as_deref())
            .or(turn.title.as_deref())
            .unwrap_or("session");
        readiness::cloud_message(&target.harness, name, native_id, turn)
    } else if turn.failure.is_some() || turn.status == "retrying" {
        format!(
            "[Herder] Child {} {}",
            child.0,
            readiness::cloud_message(
                &target.harness,
                "session",
                native_id,
                turn,
            )
        )
    } else {
        render(
            &child.0,
            native_id,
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
    authority.callback_store(|writer| {
        let mut core = CompletionCore::new(writer, now);
        core.accept_payload(
            &event,
            json!({
                "message": format!("{prefix}{body}"),
                "parent_peer": parent,
                "title": turn.title,
            }),
        )
    })
}

/// One scheduled observation. The delivery worker still owns sending, receipt
/// settlement and uncertain outcomes; this edge only admits durable rows.
fn execute_work(child_owner: &BoundOwner, work: Work) -> WorkResult {
    let mut result = WorkResult::default();
    let Work { key,child:registration,native,legacy_admission,stamp,sent,previous,explicit,.. } = work;
    result.legacy_admission = legacy_admission.map(|mut retry| {
        retry.retry_at = now().saturating_add(read_backoff::gap_ms(1));
        retry
    });
    if stopping::requested() { return result; }
    let event_feed = child_owner.callback_events.is_some();
    let policy = &child_owner.policy;
    let Ok(authority) = ScopedAuthority::new(policy.db.clone(),policy.gate.clone(),policy.generation.clone())
        else { return result; };
    let TrackedChild { reference,parent,target,completion } = &registration;
    // Only selected pending work reaches this gate, never the whole inventory.
    let gate = readiness::gate(child_owner,reference,parent);
    if let Some(retry) = &result.legacy_admission {
        let Ok((child, address, _)) = authorize_reference(&child_owner.identity, policy, &child_owner.instance, reference)
            else { return result; };
        if child != retry.child || address.native_session_id != retry.native_id {
            // The grant now names a different child; never apply old evidence to it.
            result.legacy_admission = None;
            return result;
        }
        let attempts = retry.turns.iter().map(|turn| {
            let admission = gate.admits(turn, None, &explicit, reference).then(|| {
                admit_turn(&authority, &gate, &registration, &child, &address.native_session_id, turn)
            });
            (turn.clone(), admission)
        }).collect();
        match after_admission_retry(retry.clone(), attempts) {
            AdmissionTransition::Retry(pending) => result.legacy_admission = Some(pending),
            AdmissionTransition::Settle(read) => {
                read_backoff::settle_legacy(&key, read, retry.observed_at, retry.sent);
                result.legacy_admission = None;
            }
        }
        return result;
    }
    readiness::emit(child_owner,&authority,reference,&target.native_session_id,parent,&gate);
    let controlled = child_owner.callback_control.is_some();
    let callback_inputs = profiles::profile(&child_owner.harness).callback_inputs;
    let legacy = callback_inputs && completion.is_none();
    let Some(((child,address),(Ok(observation),read_started))) = scan_work(
        native,controlled,
        || authorize_reference(&child_owner.identity,policy,&child_owner.instance,reference)
            .ok().map(|(child,address,_)|(child,address)),
        |_| !controlled && completion.as_ref().is_some_and(|callback| {
            skip_recorded_before_native_read(true,callback_recorded(child_owner,reference,&callback.turn_id))
        }),
        |(_,address)| child_owner.callback_running(address),
        |(child,address)| {
            result.reads += 1;
            let read_started = now();
            let stamp = stamp.filter(|_| controlled && address.native_session_id == target.native_session_id);
            let observation = child_owner.callback_turns(address,child,completion.as_ref().map(|callback|callback.turn_id.as_str()));
            result.open = observation.as_ref().is_ok_and(|observed| observed.open);
            if callback_inputs {
                if !legacy {
                    read_backoff::settle_callback_input(&key, now());
                } else if observation.is_err() {
                    read_backoff::settle_legacy(&key, read_backoff::Read::Failed, read_started, sent);
                }
            } else if turn_end::books_reads(read_backoff::polled(child_owner),event_feed,controlled)
                || (event_feed && controlled && observation.is_err())
            {
                let recorded:Vec<bool> = observation.as_ref().map(|observed| {
                    let db = read_store(policy).ok();
                    observed.turns.iter().map(|turn| db.as_ref().is_some_and(|db|
                        callback_recorded_in(db,reference,&turn.turn_id))).collect()
                }).unwrap_or_default();
                let read = if event_feed && controlled && observation.is_err() {
                    read_backoff::Read::Failed
                } else {
                    read_backoff::read_kind(observation.is_ok(),completion.is_some(),&recorded)
                };
                read_backoff::settle(&key,read,now());
            }
            result.stamp = stamp.map(|stamp| match &observation {
                Ok(observed) => callback_stamp(previous,stamp,observed.index_enrichment),
                Err("observation_busy") => busy_stamp(previous,stamp),
                Err(_) => CallbackStamp::settled(stamp),
            });
            (observation,read_started)
        },
    ) else { return result; };
    let running = observation.running;
    let terminal_seen = !observation.turns.is_empty();
    let mut pending = Vec::new();
    let wanted = observation.turns.into_iter().filter(|turn| {
        gate.admits(turn, completion.as_ref(), &explicit, reference)
    });
    for turn in reportable(wanted, gate.cloud) {
        let admission = admit_turn(&authority, &gate, &registration, &child, &address.native_session_id, &turn);
        if matches!(&admission,Ok(Err(completion::OutboxError::InvalidRecord))) {
            // The record is retained, explicitly unknown, and cannot be
            // overwritten or leased. Re-observe after backoff in case an
            // operator repairs the evidence, not in a hot loop.
            herder::application::log_queue::line("parent callback discovery: unresolved outbox identity");
            if !legacy {
                read_backoff::settle(&key,read_backoff::Read::Failed,now());
            }
        }
        if admission_needs_retry(&admission) {
            if legacy {
                pending.push(turn);
            } else {
                result.retry = true;
            }
        }
    }
    if legacy {
        if pending.is_empty() {
            let read = read_backoff::legacy_chat_read(running, terminal_seen);
            read_backoff::settle_legacy(&key, read, read_started, sent);
        } else {
            result.legacy_admission = Some(LegacyAdmission {
                turns: Arc::new(pending), instance: child_owner.instance.clone(),
                child, native_id: address.native_session_id, observed_at: read_started,
                running, sent,
                retry_at: now().saturating_add(read_backoff::gap_ms(1)),
            });
        }
    }
    if result.retry {
        // Another owner's short commit can temporarily own the same gate.
        // Keep the candidate queued; the next exact key lookup will skip it
        // if the row actually exists. No delivery lease is ever replayed here.
        if let Some(stamp) = result.stamp.as_mut() { stamp.retry_pending = true; }
    }
    result
}

/// Records one finished observation: its stamp, a local retry, and the
/// follow-up of an end-of-turn event whose read still saw the turn open.
fn record_result(state: &mut ScanState, key: &RegistrationKey, event: bool, event_generation: Option<u64>, result: WorkResult) {
    let retrying_admission = state.legacy_admissions.remove(key).is_some();
    if let Some(retry) = result.legacy_admission { state.legacy_admissions.insert(key.clone(), retry); }
    if retrying_admission { return; }
    if let Some(stamp) = result.stamp { state.seen.insert(key.clone(),stamp); }
    let current_generation = state.event_generation.get(key).copied();
    if event && event_generation != current_generation {
        if result.retry && !state.pending.contains(key) { state.pending.push_back(key.clone()); }
        return;
    }
    let current_event = event;
    let attempts = state.follow.get(key).copied().unwrap_or(0);
    let follow = turn_end::follow_after(current_event, result.open, attempts);
    match follow {
        Some(attempts) => { state.follow.insert(key.clone(),attempts); }
        None => { state.follow.remove(key); }
    }
    if (result.retry || follow.is_some()) && !state.pending.contains(key) { state.pending.push_back(key.clone()); }
}

/// A panic or shutdown in an observation cannot leave an owner permanently
/// occupied. The mutex is never held during a native observation.
struct Permit {
    state: std::sync::Arc<std::sync::Mutex<ScanState>>,
    owner: usize,
    key: RegistrationKey,
    event: bool,
    event_generation: Option<u64>,
}
impl Permit {
    fn finish(&self,result:WorkResult) {
        if let Ok(mut state) = self.state.lock() { record_result(&mut state,&self.key,self.event,self.event_generation,result); }
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() { state.busy.remove(&self.owner); }
    }
}

/// Observations run independently of the next scheduler pass, one in flight
/// per owner and at most PASS_BUDGET started in any pass.
pub(super) fn dispatch_plan(
    bindings: std::sync::Arc<Vec<std::sync::Arc<BoundOwner>>>,
    state: std::sync::Arc<std::sync::Mutex<ScanState>>,
    plan: ScanPlan,
) {
    for work in plan.work {
        let bindings = bindings.clone();
        let permit = Permit {state:state.clone(),owner:work.owner,key:work.key.clone(),event:work.event,event_generation:work.event_generation};
        tokio::task::spawn_blocking(move || {
            let started = std::time::Instant::now();
            let result = execute_work(&bindings[work.owner],work);
            if result.reads > 0 && started.elapsed() >= Duration::from_millis(500) {
                herder::application::log_queue::line(format!(
                    "parent callback read: thread_reads={} elapsed_ms={}", result.reads, started.elapsed().as_millis()
                ));
            }
            permit.finish(result);
        });
    }
}

// The outer regression uses the exact planner and worker, synchronously to
// deterministically observe first-pass admission and the fake delivery sink.
#[cfg(test)]
pub(super) fn scan(bindings:&[std::sync::Arc<BoundOwner>], seen:&mut HashMap<RegistrationKey,CallbackStamp>,
    pending:&mut VecDeque<RegistrationKey>, kind:ScanKind<'_>) -> (usize,usize) {
    let mut state = ScanState {seen:std::mem::take(seen),pending:std::mem::take(pending),..Default::default()};
    let reads = scan_state(bindings,&mut state,kind);
    *seen=state.seen;
    *pending=state.pending;
    (reads.0,reads.1)
}

/// The same pass over a kept scan state (the follow-ups live there).
#[cfg(test)]
pub(super) fn scan_state(bindings:&[std::sync::Arc<BoundOwner>], state:&mut ScanState, kind:ScanKind<'_>) -> (usize,usize) {
    let plan = plan_scan(bindings,state,kind);
    let mut reads=0;
    for work in plan.work {
        let (owner,key,event,event_generation)=(work.owner,work.key.clone(),work.event,work.event_generation);
        let result=execute_work(&bindings[owner],work);
        reads+=result.reads;
        record_result(state,&key,event,event_generation,result);
        state.busy.remove(&owner);
    }
    (plan.registered,reads)
}


#[test]
fn discovery_retries_only_local_outbox_store_failure() {
    use completion::{Admission,OutboxError};
    for (admission,expected) in [
        (Ok(Ok(Admission::Accepted)),false),(Ok(Ok(Admission::Duplicate)),false),
        (Ok(Ok(Admission::Conflict)),false),(Ok(Ok(Admission::Invalid)),false),
        (Ok(Err(OutboxError::StoreUnavailable)),true),(Ok(Err(OutboxError::InvalidRecord)),true),(Err("callback_store_busy"),true),
    ] { assert_eq!(admission_needs_retry(&admission),expected); }
}

#[cfg(test)]
#[path = "scan_plan_tests.rs"]
mod pure_plan_tests;
