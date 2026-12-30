//! One serial indexing worker with default or explicitly approved limits.
//! A configuration switch never grants source authority.
use super::{indexing, migration_active, settings, worker_lock, quiet_schedule::{self, CandidateDue, Schedule}, quiet_window::retention::Retention};
use serde_json::Value;
use std::{path::PathBuf, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};
use tokio::time::{Instant, sleep};

const CONTROL_CHECK: Duration = Duration::from_millis(250);
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const FAILURE_COOLDOWN: Duration = Duration::from_secs(60);

/// Defaults match the admitted shared-model rate; invalid explicit limits
/// never silently override an intended cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    interval: Duration,
    texts: usize,
}

impl Budget {
    pub(super) fn from_state(state: &Value) -> Option<Self> {
        if !migration_active(state) || state["options"]["enabled"] != true {
            return None;
        }
        let Some(limits) = state["qwen_activation"].get("indexing_budget") else {
            return Some(Self {interval:Duration::from_secs(2),texts:8});
        };
        let rate = limits["requests_per_second"].as_f64()?;
        let texts = usize::try_from(limits["texts_per_request"].as_u64()?).ok()?;
        if !rate.is_finite() || rate <= 0.0 || rate > 1_000_000_000.0 || texts == 0 {
            return None;
        }
        // Round up, never down. A rate above nanosecond precision is invalid.
        let nanos = (1_000_000_000.0 / rate).ceil();
        if !(1.0..(u64::MAX as f64)).contains(&nanos) {
            return None;
        }
        Some(Self { interval: Duration::from_nanos(nanos as u64), texts })
    }

    pub fn configured() -> Option<Self> {
        indexing::background_enabled().then(|| Self::from_state(&settings())).flatten()
    }
}

/// One limiter travels with the sole worker over all sources and batches.
/// Dropping a failed source never resets the most recent request start.
pub struct Limiter {
    budget: Budget,
    next: Option<Instant>,
    last: Option<Instant>,
    in_flight: bool,
    stop: Option<Arc<AtomicBool>>,
}

impl Limiter {
    pub fn new(budget: Budget) -> Self {
        Self { budget, next: None, last: None, in_flight:false, stop: None }
    }

    pub(super) fn batch_size(&self) -> usize {
        self.budget.texts
    }

    async fn acquire_if(&mut self, enabled: impl Fn() -> bool) -> Result<(), &'static str> {
        if self.in_flight { return Err("indexing request still in flight"); }
        loop {
            if !enabled() {
                return Err("indexing paused");
            }
            let now = Instant::now();
            let wait = self.next.map_or(Duration::ZERO, |next| next.saturating_duration_since(now));
            if wait.is_zero() {
                self.next=Some(now.checked_add(self.budget.interval).ok_or("invalid indexing request interval")?);
                self.last=Some(now);
                self.in_flight=true;
                return Ok(());
            }
            sleep(wait.min(CONTROL_CHECK)).await;
        }
    }

    /// A real 5xx or timeout fences the next background request for at least
    /// one minute after the failure. Keep any stricter configured deadline.
    pub(super) fn completed(&mut self, cooldown:bool) {
        if !self.in_flight { return; }
        if cooldown {
            let Some(next)=Instant::now().checked_add(FAILURE_COOLDOWN) else {return;};
            self.next=Some(self.next.map_or(next,|old|old.max(next)));
        }
        self.in_flight=false;
    }

    pub(super) async fn acquire(&mut self, harness: &str) -> Result<(), &'static str> {
        let budget = self.budget;
        let stop = self.stop.clone();
        self.acquire_if(|| !stop.as_ref().is_some_and(|s| s.load(Ordering::Acquire))
            && Budget::configured() == Some(budget) && indexing::enabled(harness)).await
    }
}

// Every herder-http process starts this worker; a second start in the same
// process is ignored. Across processes only the holder of the worker lock
// (worker_lock.rs) sends requests.
static STARTED: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static ELSEWHERE: AtomicBool = AtomicBool::new(false);

pub(super) fn status() -> &'static str {
    worker_lock::status(RUNNING.load(Ordering::Acquire), STARTED.load(Ordering::Acquire),
        ELSEWHERE.load(Ordering::Acquire))
}

pub struct Worker {
    stop: Arc<AtomicBool>,
    wake: Arc<tokio::sync::Notify>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.wake.notify_one();
    }
}

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
        ELSEWHERE.store(false, Ordering::Release);
        STARTED.store(false, Ordering::Release);
    }
}

/// The only source list supplied here is the HTTP daemon's explicitly trusted
/// owner-profile arguments, already admitted before this worker can start.
pub fn start(profiles: Vec<PathBuf>) -> Option<Worker> {
    if profiles.is_empty() || STARTED.swap(true, Ordering::AcqRel) {
        return None;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let task_stop = Arc::clone(&stop);
    let wake = Arc::new(tokio::sync::Notify::new());
    let task_wake = Arc::clone(&wake);
    tokio::spawn(async move {
        let _reset = Reset;
        run(profiles, task_stop, task_wake).await;
    });
    Some(Worker { stop, wake })
}

async fn run(profiles: Vec<PathBuf>, stop: Arc<AtomicBool>, wake: Arc<tokio::sync::Notify>) {
    let mut limiter: Option<Limiter> = None;
    let mut quiet = Retention::new();
    let observation_clock = std::time::Instant::now();
    // Held for the worker's life; the kernel frees it on exit or crash.
    let mut right: Option<std::fs::File> = None;
    while !stop.load(Ordering::Acquire) {
        let budget = Budget::configured();
        if worker_lock::turn(budget.is_some(), right.is_some()) == worker_lock::Turn::Claim {
            let path = worker_lock::path();
            let claim = tokio::task::spawn_blocking(move || worker_lock::try_claim(&path))
                .await.unwrap_or(Err("RAG worker lock stopped"));
            ELSEWHERE.store(matches!(claim, Ok(None)), Ordering::Release);
            right = claim.ok().flatten();
        }
        if worker_lock::turn(budget.is_some(), right.is_some()) == worker_lock::Turn::Release {
            right = None;
            quiet = Retention::new();
            ELSEWHERE.store(false, Ordering::Release);
        }
        if let Some(budget) = budget.filter(|_| right.is_some()) {
            let limit = limiter.get_or_insert_with(|| Limiter::new(budget));
            limit.stop = Some(Arc::clone(&stop));
            // Configuration edits may lower the allowed rate. Preserve the
            // previous deadline and also honour the new interval from last.
            if let Some(last) = limit.last {
                if let Some(next) = last.checked_add(budget.interval) {
                    limit.next = Some(limit.next.map_or(next, |old| old.max(next)));
                } else {
                    break;
                }
            }
            limit.budget = budget;
            if super::qdrant_ready().await && !stop.load(Ordering::Acquire) {
                RUNNING.store(true, Ordering::Release);
                sweep(&profiles, limit, &stop, &mut quiet, &observation_clock).await;
                RUNNING.store(false, Ordering::Release);
            }
        }
        // Fixed cadence; no missed-tick catch-up or second worker.
        tokio::select! {
            _ = sleep(SWEEP_INTERVAL) => {},
            _ = wake.notified() => {},
        }
    }
}

/// Pure: the order in which due sources are indexed, each with the number of
/// its owner profile. The profiles take turns, so the newest sessions of every
/// one come before the backlog of any.
fn turns<T>(queues: Vec<Vec<T>>) -> Vec<(usize, T)> {
    let mut queues: Vec<_> = queues.into_iter().map(Vec::into_iter).collect();
    let mut order = Vec::new();
    loop {
        let before = order.len();
        order.extend(queues.iter_mut().enumerate().filter_map(|(owner, queue)| queue.next().map(|item| (owner, item))));
        if order.len() == before { return order; }
    }
}

static COVERAGE: std::sync::Mutex<Option<super::coverage::Coverage>> = std::sync::Mutex::new(None);

/// The last published counts of the current or last sweep, if any ran.
pub(super) fn coverage() -> Option<super::coverage::Coverage> {
    COVERAGE.lock().ok().and_then(|saved| saved.clone())
}
fn publish(coverage: &super::coverage::Coverage) {
    if let Ok(mut saved) = COVERAGE.lock() { *saved = Some(coverage.clone()); }
}

async fn sweep(profiles: &[PathBuf], limit: &mut Limiter, stop: &Arc<AtomicBool>,
    quiet: &mut Retention, observation_clock: &std::time::Instant) {
    use super::{VectorIndex, coverage::{Coverage, outcome}, scope::IndexScope};
    let allowed = |budget| !stop.load(Ordering::Acquire) && Budget::configured() == Some(budget);
    let Some(index) = VectorIndex::configured() else { return; };
    let mut coverage = Coverage::default();
    quiet.advance(observation_clock.elapsed());
    let mut queues = Vec::with_capacity(profiles.len());
    for profile in profiles {
        if !allowed(limit.budget) { return; }
        let profile_path = profile.clone();
        // Only word index revisions and checkpoints are read here, never text.
        let discovered = tokio::task::spawn_blocking(move || {
            let found=IndexScope::for_owner_profile(profile_path)?.discovered_sources()?;
            let now=chrono::Utc::now().timestamp_millis();
            let sources=found.sources.into_iter().map(|row| {
                let due=if indexing::enabled(&row.source.harness) {
                    indexing::should_prepare(&row,now).unwrap_or_else(CandidateDue::Waiting)
                } else { CandidateDue::Waiting("indexing paused") };
                (row,due)
            }).collect::<Vec<_>>();
            Ok::<_,&'static str>((sources,found.refused,found.truncated))
        }).await.unwrap_or(Err("discovery stopped"));
        let sources = match discovered {
            Ok((sources, refused, truncated)) => {
                coverage.observe_registry_limit(truncated);
                refused.into_iter().for_each(|reason| coverage.refuse(reason));
                let mut ready=Vec::new();
                let observed_at=observation_clock.elapsed();
                for (row,due) in sources {
                    match quiet_schedule::schedule(quiet,&row,due,observed_at) {
                        Schedule::Current=>coverage.current(row.partial),
                        Schedule::Waiting(reason)=>coverage.defer(row.partial,reason),
                        Schedule::Ready(gate)=>{
                            coverage.due(row.partial);
                            ready.push((row.source,gate));
                        }
                    }
                }
                ready
            }
            Err(reason) => { coverage.refuse_profile(reason); Vec::new() }
        };
        publish(&coverage);
        queues.push(sources);
    }
    for (owner, (source, gate)) in turns(queues) {
        let profile = &profiles[owner];
        if !allowed(limit.budget) { return; }
        if !indexing::enabled(&source.harness) { continue; }
        let harness = source.harness;
        let source_id = source.source;
        let path = profile.clone();
        let read_harness = harness.clone();
        let read_source = source_id.clone();
        let expected_budget=limit.budget;
        let read_stop=Arc::clone(stop);
        let prepared = tokio::task::spawn_blocking(move || {
            if read_stop.load(Ordering::Acquire) || Budget::configured()!=Some(expected_budget) || !indexing::enabled(&read_harness) {
                return Err("indexing paused");
            }
            // Fresh authority at the exact source boundary, then skip
            // unchanged sources before any text is read.
            let permit = IndexScope::for_owner_profile(path)?.authorize(&read_harness, &read_source)?;
            if read_stop.load(Ordering::Acquire) || Budget::configured()!=Some(expected_budget) {
                return Err("indexing paused");
            }
            indexing::prepare_scheduled_source(permit, chrono::Utc::now().timestamp_millis(), &gate)
        }).await.unwrap_or(Err("indexing stopped"));
        let result = match prepared {
            Ok(Some(prepared)) => {
                if !allowed(limit.budget) { return; }
                // Source-specific failure (including revoked authority) never
                // starts another concurrent task; other sources stay eligible.
                index.index_prepared_with_budget(prepared, limit, ||{}).await.map(|_| ())
            }
            Ok(None) => Ok(()),
            Err(reason) => Err(reason),
        };
        coverage.settle(outcome(result));
        publish(&coverage);
    }
    coverage.complete = true;
    publish(&coverage);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    fn activation() -> Value {
        json!({"options":{"enabled":true},"qwen_activation":{
            "collection":super::super::COLLECTION,"model":super::super::MODEL,
            "dimensions":super::super::DIMENSIONS,"verified":true}})
    }

    #[test]
    fn every_profile_gets_its_newest_sources_before_any_backlog() {
        let order = turns(vec![vec!["codex new", "codex old", "codex older"], vec![], vec!["claude new", "claude old"]]);
        assert_eq!(order, [(0, "codex new"), (2, "claude new"), (0, "codex old"), (2, "claude old"), (0, "codex older")]);
    }
    #[test]
    fn verified_activation_defaults_operator_rate_but_rejects_malformed_explicit_limits() {
        let mut state = activation();
        assert_eq!(Budget::from_state(&state), Some(Budget{interval:Duration::from_secs(2),texts:8}));
        for bad in [
            Value::Null,
            json!({"requests_per_second":0,"texts_per_request":8}),
            json!({"requests_per_second":2,"texts_per_request":0}),
            json!({"requests_per_second":2}),
            json!({"requests_per_second":-1,"texts_per_request":8}),
            json!({"requests_per_second":1e-30,"texts_per_request":8}),
        ] {
            state["qwen_activation"]["indexing_budget"] = bad;
            assert_eq!(Budget::from_state(&state), None);
        }
        state["qwen_activation"]["indexing_budget"] = json!({"requests_per_second":2,"texts_per_request":8});
        assert_eq!(Budget::from_state(&state), Some(Budget{interval:Duration::from_millis(500),texts:8}));
        state["qwen_activation"]["indexing_budget"] = json!({"requests_per_second":0.5,"texts_per_request":8});
        assert_eq!(Budget::from_state(&state), Some(Budget{interval:Duration::from_secs(2),texts:8}));
        state["qwen_activation"]["verified"] = json!(false);
        assert_eq!(Budget::from_state(&state), None);
    }

    #[tokio::test(start_paused = true)]
    async fn serial_requests_have_no_burst_and_disabled_wait_never_calls_worker() {
        let mut limiter = Limiter::new(Budget{interval:Duration::from_secs(1),texts:3});
        let start = Instant::now();
        let calls = Cell::new(0);
        for expected in [0,1,2] {
            limiter.acquire_if(|| true).await.unwrap();
            calls.set(calls.get()+1);
            assert_eq!(Instant::now()-start, Duration::from_secs(expected));
            assert_eq!(limiter.batch_size(),3);
            limiter.completed(false);
        }
        let disable_at=Instant::now()+Duration::from_millis(250);
        assert_eq!(limiter.acquire_if(|| Instant::now() < disable_at).await, Err("indexing paused"));
        assert_eq!(Instant::now(),disable_at);
        assert_eq!(calls.get(),3);
        assert_eq!(limiter.acquire_if(|| false).await,Err("indexing paused"));
        assert_eq!(calls.get(),3);
    }
    #[tokio::test(start_paused = true)]
    async fn default_serial_rate_and_provider_failure_cooldown_apply_to_next_request() {
        let mut limiter=Limiter::new(Budget::from_state(&activation()).unwrap());
        assert_eq!(limiter.batch_size(),8);
        let start=Instant::now();
        limiter.acquire_if(||true).await.unwrap();
        assert_eq!(limiter.acquire_if(||true).await,Err("indexing request still in flight"));
        sleep(Duration::from_millis(500)).await;
        limiter.completed(false);
        limiter.acquire_if(||true).await.unwrap();
        assert_eq!(Instant::now()-start,Duration::from_secs(2));
        sleep(Duration::from_millis(250)).await;
        limiter.completed(true);
        let disable=Instant::now()+Duration::from_millis(250);
        assert_eq!(limiter.acquire_if(||Instant::now()<disable).await,Err("indexing paused"));
        limiter.acquire_if(||true).await.unwrap();
        assert_eq!(Instant::now()-start,Duration::from_millis(62250));
        limiter.completed(false);
        limiter.acquire_if(||true).await.unwrap();
        assert_eq!(Instant::now()-start,Duration::from_millis(64250));
        limiter.completed(false);
    }

}
