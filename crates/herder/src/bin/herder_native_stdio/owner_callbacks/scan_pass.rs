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

/// All registration metadata is used for cycle checks, but only pending
/// candidates enter the bounded work queue. No native read happens here.
#[derive(Default)]
pub(super) struct ScanState {
    seen: HashMap<RegistrationKey, CallbackStamp>,
    pending: VecDeque<RegistrationKey>,
    busy: HashSet<usize>,
    streak: HashMap<usize, u8>,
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
    stamp: Option<i64>,
    previous: Option<CallbackStamp>,
    explicit: std::sync::Arc<HashSet<(String,String)>>,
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
            let mut children=tracked_children(b).ok()?;
            let evidence=evidence::Evidence::load(b,&mut children).unwrap_or_default();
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
                // Matches the worker: a confirmed input intent owns the callback.
                readiness:evidence.readiness(&child.reference) && child.input_intent.is_none(),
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
    if !matches!(kind,ScanKind::Reactive(_)) { reconcile_seen(&mut state.seen,&current); }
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
            let facts=schedule::Facts {
                included:scan_includes(kind,&owner.instance,owner.event_feed,owner.callback_inputs,&child.target.native_session_id)
                    && (!matches!(kind,ScanKind::InputPolling)||child.completion.is_some()),
                queued:queued.contains(&key),
                explicit:child.completion.is_some(),recorded,controlled:owner.controlled,
                changed:!unchanged(&state.seen,&key,stamp.as_ref()),
                // Callback-input owners use age-based pacing; other owners keep today's rule.
                due:if owner.callback_inputs {
                    read_backoff::due_by_age(backoff,at,sent)
                } else {
                    read_backoff::due_or_sent(backoff,at,||sent)
                },
                readiness,new_send:read_backoff::sent_after(backoff,sent),
            };
            let Some(choice)=schedule::choose(facts) else { continue; };
            rows.push((key.clone(),owner.index,choice.urgent));
            work.insert(key.clone(),Work {
                owner:owner.index,previous:state.seen.get(&key).copied(),key,child,
                native:choice.native,stamp,explicit:explicit.clone(),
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

#[derive(Default)]
struct WorkResult {
    reads: usize,
    stamp: Option<CallbackStamp>,
    retry: bool,
}

fn admission_needs_retry(admission: &Result<Result<completion::Admission,completion::OutboxError>,&'static str>) -> bool {
    // Only a local store failure is retried at the discovery edge. A
    // duplicate/conflict/invalid admission is not another send attempt.
    matches!(admission,Err(_) | Ok(Err(completion::OutboxError::StoreUnavailable|completion::OutboxError::InvalidRecord)))
}

/// One scheduled observation. The delivery worker still owns sending, receipt
/// settlement and uncertain outcomes; this edge only admits durable rows.
fn execute_work(child_owner: &BoundOwner, work: Work) -> WorkResult {
    execute_work_with(child_owner, work, &readiness::gate)
}

type GateOf<'a> = &'a dyn Fn(&BoundOwner, &str, &DeliveryPeer) -> readiness::Gate;

fn execute_work_with(child_owner: &BoundOwner, work: Work, gate_of: GateOf<'_>) -> WorkResult {
    let mut result = WorkResult::default();
    if stopping::requested() { return result; }
    let Work { key,child,native,stamp,previous,explicit,.. } = work;
    let policy = &child_owner.policy;
    let Ok(authority) = ScopedAuthority::new(policy.db.clone(),policy.gate.clone(),policy.generation.clone())
        else { return result; };
    let TrackedChild { reference,parent,target,completion,input_intent } = child;
    // Only selected pending work reaches this gate, never the whole inventory.
    let mut gate = gate_of(child_owner,&reference,&parent);
    // A confirmed OpenCode input settles under its own intent. The watchdog
    // readiness row of the same run has another key, so it must not emit too.
    if input_intent.is_some() {
        gate.continuation = false;
    }
    readiness::emit(child_owner,&authority,&reference,&target.native_session_id,&parent,&gate);
    let controlled = child_owner.callback_control.is_some();
    let Some(((child,address),Ok(observation))) = scan_work(
        native,controlled,
        || authorize_reference(&child_owner.identity,policy,&child_owner.instance,&reference)
            .ok().map(|(child,address,_)|(child,address)),
        |_| !controlled && completion.as_ref().is_some_and(|callback| {
            skip_recorded_before_native_read(true,callback_recorded(child_owner,&reference,&callback.turn_id)
                || input_intent.as_ref().is_some_and(|id| callback_recorded(child_owner,&reference,id)))
        }),
        |(_,address)| child_owner.callback_running(address),
        |(child,address)| {
            result.reads += 1;
            let stamp = stamp.filter(|_| controlled && address.native_session_id == target.native_session_id);
            let observation = child_owner.callback_turns(address,child,completion.as_ref().map(|callback|callback.turn_id.as_str()));
            if profiles::profile(&child_owner.harness).callback_inputs {
                read_backoff::settle_callback_input(&key, now());
            } else if read_backoff::polled(child_owner) {
                let recorded:Vec<bool> = observation.as_ref().map(|observed| {
                    let db = read_store(policy).ok();
                    observed.turns.iter().map(|turn| db.as_ref().is_some_and(|db|
                        callback_recorded_in(db,&reference,&turn.turn_id))).collect()
                }).unwrap_or_default();
                read_backoff::settle(&key,read_backoff::read_kind(observation.is_ok(),completion.is_some(),&recorded),now());
            }
            result.stamp = stamp.map(|stamp| match &observation {
                Ok(observed) => callback_stamp(previous,stamp,observed.index_enrichment),
                Err("observation_busy") => busy_stamp(previous,stamp),
                Err(_) => CallbackStamp::settled(stamp),
            });
            observation
        },
    ) else { return result; };
    let prefix = completion::callback_message_prefix();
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
            event_id: input_intent.clone().unwrap_or_else(|| turn.turn_id.clone()),
            child: child.clone(),
            parent: Some(gate.parent_ref.clone()),
            confirmed: true,
            parent_stopped: false,
        };
        // The row exists before any send. A rediscovered turn finds it
        // and changes nothing.
        let admission = authority.callback_store(|writer| {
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
        if matches!(&admission,Ok(Err(completion::OutboxError::InvalidRecord))) {
            // The record is retained, explicitly unknown, and cannot be
            // overwritten or leased. Re-observe after backoff in case an
            // operator repairs the evidence, not in a hot loop.
            herder::application::log_queue::line("parent callback discovery: unresolved outbox identity");
            read_backoff::settle(&key,read_backoff::Read::Failed,now());
        }
        result.retry |= admission_needs_retry(&admission);
    }
    if result.retry {
        // Another owner's short commit can temporarily own the same gate.
        // Keep the candidate queued; the next exact key lookup will skip it
        // if the row actually exists. No delivery lease is ever replayed here.
        if let Some(stamp) = result.stamp.as_mut() { stamp.retry_pending = true; }
    }
    result
}

#[cfg(test)]
fn finish_work(state: &mut ScanState, owner: usize, key: RegistrationKey, result: WorkResult) {
    if let Some(stamp) = result.stamp { state.seen.insert(key.clone(),stamp); }
    if result.retry && !state.pending.contains(&key) { state.pending.push_back(key); }
    state.busy.remove(&owner);
}

/// A panic or shutdown in an observation cannot leave an owner permanently
/// occupied. The mutex is never held during a native observation.
struct Permit {
    state: std::sync::Arc<std::sync::Mutex<ScanState>>,
    owner: usize,
    key: RegistrationKey,
}
impl Permit {
    fn finish(&self,result:WorkResult) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(stamp) = result.stamp { state.seen.insert(self.key.clone(),stamp); }
            if result.retry && !state.pending.contains(&self.key) { state.pending.push_back(self.key.clone()); }
        }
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
        let permit = Permit {state:state.clone(),owner:work.owner,key:work.key.clone()};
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
    scan_gated(bindings,seen,pending,kind,&readiness::gate)
}

/// The same pass with an explicit watchdog gate, for runs the fixture
/// cannot make the real watchdog continue.
#[cfg(test)]
pub(super) fn scan_gated(bindings:&[std::sync::Arc<BoundOwner>], seen:&mut HashMap<RegistrationKey,CallbackStamp>,
    pending:&mut VecDeque<RegistrationKey>, kind:ScanKind<'_>, gate_of:GateOf<'_>) -> (usize,usize) {
    let mut state = ScanState {seen:std::mem::take(seen),pending:std::mem::take(pending),..Default::default()};
    let plan = plan_scan(bindings,&mut state,kind);
    let mut reads=0;
    for work in plan.work {
        let owner=work.owner;
        let key=work.key.clone();
        let result=execute_work_with(&bindings[owner],work,gate_of);
        reads+=result.reads;
        finish_work(&mut state,owner,key,result);
    }
    *seen=state.seen;
    *pending=state.pending;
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
