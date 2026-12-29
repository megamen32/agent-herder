//! One serial indexing worker with adaptive or explicitly approved limits.
//! A configuration switch never grants source authority.
use super::{indexing, migration_active, settings};
use serde_json::Value;
use std::{path::PathBuf, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};
use tokio::time::{Instant, sleep};

const CONTROL_CHECK: Duration = Duration::from_millis(250);
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Missing limits use conservative adaptive pacing; invalid explicit limits
/// never silently override an intended cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    interval: Option<Duration>,
    texts: usize,
}

impl Budget {
    pub(super) fn from_state(state: &Value) -> Option<Self> {
        if !migration_active(state) || state["options"]["enabled"] != true {
            return None;
        }
        let Some(limits) = state["qwen_activation"].get("indexing_budget") else {
            return Some(Self {interval:None,texts:16});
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
        Some(Self { interval: Some(Duration::from_nanos(nanos as u64)), texts })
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

    pub fn batch_size(&self) -> usize {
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
                if let Some(interval)=self.budget.interval {
                    self.next=Some(now.checked_add(interval).ok_or("invalid indexing request interval")?);
                }
                self.last=Some(now);
                self.in_flight=true;
                return Ok(());
            }
            sleep(wait.min(CONTROL_CHECK)).await;
        }
    }

    /// Called for every completed embedding request, success or failure.
    /// Adaptive pacing waits one full measured request duration after the
    /// response; it cannot accumulate credit while idle.
    pub fn completed(&mut self) {
        if !self.in_flight { return; }
        if self.budget.interval.is_none() {
            let now=Instant::now();
            let elapsed=now.saturating_duration_since(self.last.expect("active request"));
            let Some(next)=now.checked_add(elapsed) else { return; };
            self.next=Some(next);
        }
        self.in_flight=false;
    }

    pub async fn acquire(&mut self, harness: &str) -> Result<(), &'static str> {
        let budget = self.budget;
        let stop = self.stop.clone();
        self.acquire_if(|| !stop.as_ref().is_some_and(|s| s.load(Ordering::Acquire))
            && Budget::configured() == Some(budget) && indexing::enabled(harness)).await
    }
}

// Only the HTTP owner lifecycle starts this guard. A second start is ignored;
// no task is detached silently from its owner.
static STARTED: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);

pub(super) fn status() -> &'static str {
    if RUNNING.load(Ordering::Acquire) {
        "running"
    } else if STARTED.load(Ordering::Acquire) {
        "idle"
    } else {
        "paused"
    }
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
    while !stop.load(Ordering::Acquire) {
        if let Some(budget) = Budget::configured() {
            let limit = limiter.get_or_insert_with(|| Limiter::new(budget));
            limit.stop = Some(Arc::clone(&stop));
            // Configuration edits may lower the allowed rate. Preserve the
            // previous deadline and also honour the new interval from last.
            if let (Some(last),Some(interval)) = (limit.last,budget.interval) {
                if let Some(next) = last.checked_add(interval) {
                    limit.next = Some(limit.next.map_or(next, |old| old.max(next)));
                } else {
                    break;
                }
            }
            limit.budget = budget;
            if super::qdrant_ready().await && !stop.load(Ordering::Acquire) {
                RUNNING.store(true, Ordering::Release);
                sweep(&profiles, limit, &stop).await;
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

async fn sweep(profiles: &[PathBuf], limit: &mut Limiter, stop: &Arc<AtomicBool>) {
    use super::{VectorIndex, indexing::Document, scope::IndexScope};
    let allowed = |budget| !stop.load(Ordering::Acquire) && Budget::configured() == Some(budget);
    let Some(index) = VectorIndex::configured() else { return; };
    for profile in profiles {
        if !allowed(limit.budget) { return; }
        let profile_path = profile.clone();
        let Ok(Ok(sources)) = tokio::task::spawn_blocking(move || {
            IndexScope::for_owner_profile(profile_path)?.sources()
        }).await else { continue; };
        for source in sources {
            if !allowed(limit.budget) { return; }
            if !indexing::enabled(&source.harness) { continue; }
            let harness = source.harness;
            let source_id = source.source;
            let path = profile.clone();
            let read_harness = harness.clone();
            let read_source = source_id.clone();
            let expected_budget=limit.budget;
            let read_stop=Arc::clone(stop);
            let Ok(Ok((permit, transcript))) = tokio::task::spawn_blocking(move || {
                if read_stop.load(Ordering::Acquire) || Budget::configured()!=Some(expected_budget) || !indexing::enabled(&read_harness) {
                    return Err("indexing paused");
                }
                // Fresh authority at the exact source boundary.
                let permit = IndexScope::for_owner_profile(path)?.authorize(&read_harness, &read_source)?;
                let transcript = super::source::read(&permit).map_err(|_| "source read unavailable")?;
                Ok((permit, transcript))
            }).await else { continue; };
            if !allowed(limit.budget) { return; }
            // Source-specific failure (including revoked authority) never starts
            // another concurrent task; other approved sources remain eligible.
            let _ = index.index_with_budget(&permit, &Document{
                harness:&harness, source:&source_id, id:&transcript.id,
                title:&transcript.title, directory:&transcript.cwd,
            }, transcript.messages, limit).await;
        }
    }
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
    fn verified_activation_defaults_adaptive_but_rejects_malformed_explicit_limits() {
        let mut state = activation();
        assert_eq!(Budget::from_state(&state), Some(Budget{interval:None,texts:16}));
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
        assert_eq!(Budget::from_state(&state), Some(Budget{interval:Some(Duration::from_millis(500)),texts:8}));
        state["qwen_activation"]["verified"] = json!(false);
        assert_eq!(Budget::from_state(&state), None);
    }

    #[tokio::test(start_paused = true)]
    async fn serial_requests_have_no_burst_and_disabled_wait_never_calls_worker() {
        let mut limiter = Limiter::new(Budget{interval:Some(Duration::from_secs(1)),texts:3});
        let start = Instant::now();
        let calls = Cell::new(0);
        for expected in [0,1,2] {
            limiter.acquire_if(|| true).await.unwrap();
            calls.set(calls.get()+1);
            assert_eq!(Instant::now()-start, Duration::from_secs(expected));
            assert_eq!(limiter.batch_size(),3);
            limiter.completed();
        }
        let disable_at=Instant::now()+Duration::from_millis(250);
        assert_eq!(limiter.acquire_if(|| Instant::now() < disable_at).await, Err("indexing paused"));
        assert_eq!(Instant::now(),disable_at);
        assert_eq!(calls.get(),3);
        assert_eq!(limiter.acquire_if(|| false).await,Err("indexing paused"));
        assert_eq!(calls.get(),3);
    }
    #[tokio::test(start_paused = true)]
    async fn adaptive_waits_measured_request_duration_and_cannot_catch_up() {
        let mut limiter=Limiter::new(Budget{interval:None,texts:16});
        assert_eq!(limiter.batch_size(),16);
        let start=Instant::now();
        for (elapsed,expected_start) in [(100,0),(750,200),(20,1700)] {
            limiter.acquire_if(||true).await.unwrap();
            assert_eq!(Instant::now()-start,Duration::from_millis(expected_start));
            assert_eq!(limiter.acquire_if(||true).await,Err("indexing request still in flight"));
            sleep(Duration::from_millis(elapsed)).await;
            limiter.completed();
        }
        // Disabled during adaptive cooldown: no next request.
        let disable=Instant::now()+Duration::from_millis(10);
        assert_eq!(limiter.acquire_if(||Instant::now()<disable).await,Err("indexing paused"));
        // The limiter wakes on its precise cooldown (20ms); no request.
        assert_eq!(Instant::now()-start,Duration::from_millis(1740));
        sleep(Duration::from_secs(30)).await;
        let resumed=Instant::now();
        limiter.acquire_if(||true).await.unwrap();
        assert_eq!(Instant::now(),resumed);
        sleep(Duration::from_millis(120)).await;
        limiter.completed();
        limiter.acquire_if(||true).await.unwrap();
        assert_eq!(Instant::now()-resumed,Duration::from_millis(240));
        limiter.completed();
    }

}
