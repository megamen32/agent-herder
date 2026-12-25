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
impl ScanState { pub(super) fn busy_count(&self) -> usize { self.busy.len() } }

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

pub(super) fn plan_scan(
    bindings: &[BoundOwner],
    state: &mut ScanState,
    kind: ScanKind<'_>,
) -> ScanPlan {
    if stopping::requested() { return ScanPlan::default(); }
    let queued: HashSet<_> = state.pending.iter().cloned().collect();
    let groups: Vec<_> = bindings.iter().enumerate()
        .filter(|(_, b)| b.adapter_available)
        .filter_map(|(index, b)| {
            let children = tracked_children(b).ok()?;
            // If receipt evidence is temporarily unavailable, do not claim
            // an old turn is settled; the bounded queue and fresh check at
            // the actual read edge still keep the operation safe.
            let evidence = evidence::Evidence::load(b, &children).unwrap_or_default();
            let stamps = b.callback_stamps(&children.iter()
                .filter(|child| scan_includes(kind, b, &child.target.native_session_id)
                    || queued.contains(&registration_key(&b.policy.db,&b.policy.generation,&b.policy.principal.0,child)))
                .map(|child| child.target.native_session_id.clone()).collect::<Vec<_>>());
            Some((index,b,children,evidence,stamps))
        }).collect();
    let registered = groups.iter().map(|(_,_,children,_,_)| children.len()).sum();
    let mut edges = HashMap::<_,HashMap<_,_>>::new();
    let mut current = HashSet::new();
    for (_,binding,children,_,_) in &groups {
        let policy = &binding.policy;
        let parents = edges.entry(policy.principal.0.clone()).or_default();
        for child in children {
            parents.insert(child.target.clone(), child.parent.clone());
            current.insert(registration_key(&policy.db,&policy.generation,&policy.principal.0,child));
        }
    }
    if !matches!(kind,ScanKind::Reactive(_)) { reconcile_seen(&mut state.seen,&current); }
    let mut rows = Vec::new();
    let mut work = HashMap::new();
    let at = now();
    for (index,binding,children,evidence,stamps) in groups {
        let policy = &binding.policy;
        let controlled = binding.callback_control.is_some();
        let polled = read_backoff::polled(binding);
        let explicit = std::sync::Arc::new(children.iter().filter_map(|child| {
            child.completion.as_ref().map(|callback|(child.reference.clone(),callback.turn_id.clone()))
        }).collect::<HashSet<_>>());
        for child in stopping::until_stopped(children,stopping::requested) {
            let key = registration_key(&policy.db,&policy.generation,&policy.principal.0,&child);
            if cyclic(&child.target,&edges[&policy.principal.0]) { continue; }
            let stamp = controlled.then(|| stamps.get(&child.target.native_session_id).copied()).flatten();
            let mut facts = schedule::Facts {
                included: scan_includes(kind,binding,&child.target.native_session_id)
                    && (!matches!(kind,ScanKind::InputPolling) || child.completion.is_some()),
                queued: queued.contains(&key),
                explicit: child.completion.is_some(),
                recorded: evidence.recorded(&child),
                controlled,
                changed: !unchanged(&state.seen,&key,stamp.as_ref()),
                due: true,
                readiness: evidence.readiness(&child.reference),
                new_send: false,
            };
            // Do not even consult the backoff book for a known settled
            // one-shot enrollment. Legacy/recovery candidates stay bounded.
            if polled && schedule::choose(facts).is_some_and(|choice| choice.native) {
                let sent = evidence.last_send(&child.reference);
                facts.due = read_backoff::is_due(&key,at,||sent);
                facts.new_send = read_backoff::new_send(&key,sent);
            }
            let Some(choice) = schedule::choose(facts) else { continue; };
            rows.push((key.clone(),index,choice.urgent));
            work.insert(key.clone(),Work {
                owner:index, previous:state.seen.get(&key).copied(),key,child,
                native:choice.native,stamp,explicit:explicit.clone(),
            });
        }
    }
    let pending = rows.len();
    let free = read_backoff::PASS_BUDGET.saturating_sub(state.busy.len());
    let selected = schedule::schedule(&rows,&mut state.pending,&state.busy,&mut state.streak,free);
    let work = selected.into_iter().filter_map(|key| {
        let job = work.remove(&key)?;
        state.busy.insert(job.owner);
        Some(job)
    }).collect();
    ScanPlan { registered,pending,work }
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
    matches!(admission,Err(_) | Ok(Err(_)))
}

/// One scheduled observation. The delivery worker still owns sending, receipt
/// settlement and uncertain outcomes; this edge only admits durable rows.
fn execute_work(child_owner: &BoundOwner, work: Work) -> WorkResult {
    let mut result = WorkResult::default();
    if stopping::requested() { return result; }
    let Work { key,child,native,stamp,previous,explicit,.. } = work;
    let policy = &child_owner.policy;
    let Ok(authority) = ScopedAuthority::new(policy.db.clone(),policy.gate.clone(),policy.generation.clone())
        else { return result; };
    let TrackedChild { reference,parent,target,completion } = child;
    // Only selected pending work reaches this gate, never the whole inventory.
    let gate = readiness::gate(child_owner,&reference,&parent);
    readiness::emit(child_owner,&authority,&reference,&target.native_session_id,&parent,&gate);
    let controlled = child_owner.callback_control.is_some();
    let Some(((child,address),Ok(observation))) = scan_work(
        native,controlled,
        || authorize_reference(&child_owner.identity,policy,&child_owner.instance,&reference)
            .ok().map(|(child,address,_)|(child,address)),
        |_| !controlled && completion.as_ref().is_some_and(|callback| {
            skip_recorded_before_native_read(true,callback_recorded(child_owner,&reference,&callback.turn_id))
        }),
        |(_,address)| child_owner.callback_running(address),
        |(child,address)| {
            result.reads += 1;
            let stamp = stamp.filter(|_| controlled && address.native_session_id == target.native_session_id);
            let observation = child_owner.callback_turns(address,child,completion.as_ref().map(|callback|callback.turn_id.as_str()));
            if read_backoff::polled(child_owner) {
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
            event_id: turn.turn_id.clone(),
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
    bindings: std::sync::Arc<Vec<BoundOwner>>,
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
pub(super) fn scan(bindings:&[BoundOwner], seen:&mut HashMap<RegistrationKey,CallbackStamp>,
    pending:&mut VecDeque<RegistrationKey>, kind:ScanKind<'_>) -> (usize,usize) {
    let mut state = ScanState {seen:std::mem::take(seen),pending:std::mem::take(pending),..Default::default()};
    let plan = plan_scan(bindings,&mut state,kind);
    let mut reads=0;
    for work in plan.work {
        let owner=work.owner;
        let key=work.key.clone();
        let result=execute_work(&bindings[owner],work);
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
        (Ok(Err(OutboxError::StoreUnavailable)),true),(Err("callback_store_busy"),true),
    ] { assert_eq!(admission_needs_retry(&admission),expected); }
}
