//! Schedule the watchdog, not the other automation sharing its owner slot.
//! The owner slot still serializes ticks, but a watchdog pass has its own
//! wake source and never opens SQLite on a periodic automation tick.
use super::*;
use crate::store::change_signal::{Signal, Wake};
use notify::RecommendedWatcher;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

const RETRY_SECS: u64 = 2;

pub(super) fn now() -> u64 {
    Utc::now().timestamp().max(0) as u64
}

fn full_interval(value: Option<&str>) -> u64 {
    value
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&seconds| seconds > 0)
        .unwrap_or(300)
        .clamp(1, 86_400)
}

#[derive(Default)]
struct Deadlines {
    full: u64,
    due: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
enum Pass {
    Full,
    Ready,
    Sleep,
}

fn pass(state: &Deadlines, now: u64, change: Option<Wake>) -> Pass {
    if now >= state.full || matches!(change, Some(Wake::Roster)) {
        Pass::Full
    } else if change.is_some() || state.due.is_some_and(|due| now >= due) {
        Pass::Ready
    } else {
        Pass::Sleep
    }
}

pub(super) struct Next {
    started: u64,
    due: Option<u64>,
}

impl Next {
    pub(super) fn new(started: u64) -> Self {
        Self { started, due: None }
    }

    pub(super) fn include(&mut self, due: Option<u64>) {
        if let Some(due) = due {
            self.due = Some(self.due.map_or(due, |current| current.min(due)));
        }
    }

    pub(super) fn retry(&mut self) {
        self.include(Some(self.started.saturating_add(RETRY_SECS)));
    }
}

struct Watch {
    signal: Arc<Signal>,
    watcher: Option<RecommendedWatcher>,
    dirs: HashSet<PathBuf>,
    healthy: bool,
}

impl Watch {
    fn new() -> Self {
        Self {
            signal: Arc::new(Signal::journal_only()),
            watcher: None,
            dirs: HashSet::new(),
            healthy: true,
        }
    }

    fn attach(&mut self, db: &Path) {
        if self.watcher.is_none() {
            self.watcher = self.signal.watch().ok();
        }
        let healthy = self.signal.watch_paths(
            HashSet::from([db.to_owned()]),
            &mut self.dirs,
            self.watcher.as_mut(),
        );
        if self.healthy && !healthy {
            crate::application::log_queue::line(
                "stall watchdog: store watcher unavailable; using timed polls until it recovers",
            );
        }
        self.healthy = healthy;
    }
}

struct Driver {
    watch: Watch,
    deadlines: Deadlines,
    interval: u64,
    last_pass: Option<tokio::time::Instant>,
}

#[derive(Default)]
pub(in super::super) struct Schedule(Mutex<Option<Driver>>);

impl Schedule {
    pub(super) async fn wait(&self) {
        let (signal, deadline, last_pass) = {
            let slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let Some(driver) = slot.as_ref() else { return };
            let full = driver.deadlines.full;
            (
                driver.watch.signal.clone(),
                driver.deadlines.due.map_or(full, |due| due.min(full)),
                driver.last_pass,
            )
        };
        let wall_ms = Utc::now().timestamp_millis().max(0) as u64;
        let remaining = deadline.saturating_mul(1_000).saturating_sub(wall_ms);
        tokio::select! {
            biased;
            _ = tokio::time::sleep(Duration::from_millis(remaining)) => {}
            _ = async {
                // In a busy store, including writes made by the watchdog
                // itself, do not exceed the old rate for journal hints.
                // A real session deadline is not subject to this cooldown.
                if let Some(last) = last_pass {
                    tokio::time::sleep_until(last + Duration::from_secs(RETRY_SECS)).await;
                }
                signal.wait_for_change().await;
            } => {}
        }
    }

    pub(super) fn begin(&self, db: &Path, now: u64) -> bool {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| Driver {
            watch: Watch::new(),
            deadlines: Deadlines::default(),
            last_pass: None,
            interval: full_interval(
                std::env::var("HERDER_STORE_FULL_PASS_SECONDS")
                    .ok()
                    .as_deref(),
            ),
        });
        let change = driver.watch.signal.take_changes();
        if matches!(change, Some(Wake::Roster)) {
            // Recover from a lost watch as well as a lost event.
            driver.watch.watcher = None;
            driver.watch.dirs.clear();
        }
        let action = pass(&driver.deadlines, now, change);
        if action != Pass::Sleep {
            driver.last_pass = Some(tokio::time::Instant::now());
        }
        match action {
            Pass::Full => {
                driver.watch.attach(db);
                let delay = if driver.watch.healthy {
                    driver.interval
                } else {
                    RETRY_SECS
                };
                driver.deadlines.full = now.saturating_add(delay);
                true
            }
            Pass::Ready => true,
            Pass::Sleep => false,
        }
    }

    pub(super) fn finish(&self, next: Next) {
        if let Some(driver) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            driver.deadlines.due = next.due;
        }
    }
}

/// A scope-indexed read after a pass also finds schedules already persisted
/// before startup, and schedules installed inside the continuation helpers.
/// Past deadlines in parked/stopped rows must not create a hot loop.
fn persisted_due(
    db: &rusqlite::Connection,
    scope: &str,
    after: u64,
) -> rusqlite::Result<Option<u64>> {
    db.query_row(
        "SELECT min(json_extract(value_json,'$.due')) FROM settings WHERE scope=?1
         AND json_type(value_json,'$.due')='integer' AND json_extract(value_json,'$.due')>?2",
        rusqlite::params![scope, after],
        |row| row.get(0),
    )
}

impl WaitAutomationApplication {
    pub(super) fn next_watchdog_due(
        &self,
        identity: &ConnectionIdentity,
        after: u64,
    ) -> Result<Option<u64>> {
        let Some(watchdog) = &self.watchdog else {
            return Ok(None);
        };
        let principal = self.source.principal(identity)?;
        let instance = &self.source.instance.instance_id;
        let stall = !matches!(&watchdog.targets, Targets::Explicit(targets) if targets.is_empty());
        let handoff =
            crate::adapters::ahap_dispatch::manifest::caps(self.source.harness()).gen_ui_handoff;
        if !stall && !handoff {
            return Ok(None);
        }
        let reader = self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?;
        let mut next = Next::new(after);
        for (enabled, kind, idle) in [
            (stall, "stall", &watchdog.idle_stall),
            (handoff, "handoff", &watchdog.idle_handoff),
        ] {
            if enabled {
                let scope = json!([kind, principal, instance]).to_string();
                next.include(
                    persisted_due(reader.connection(), &scope, after)
                        .map_err(|_| "store_unavailable")?,
                );
                next.include(idle.next(after));
            }
        }
        Ok(next.due)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_store_hint_or_a_deadline_runs_a_pass() {
        let schedule = Deadlines {
            full: 310,
            due: Some(20),
        };
        assert_eq!(pass(&Deadlines::default(), 10, None), Pass::Full);
        assert_eq!(pass(&schedule, 10, None), Pass::Sleep);
        assert_eq!(
            pass(&schedule, 10, Some(Wake::Changed(HashSet::new()))),
            Pass::Ready
        );
        assert_eq!(pass(&schedule, 10, Some(Wake::Roster)), Pass::Full);
        assert_eq!(pass(&schedule, 20, None), Pass::Ready);
        assert_eq!(
            pass(&schedule, 310, Some(Wake::Changed(HashSet::new()))),
            Pass::Full
        );
    }

    #[test]
    fn the_backstop_interval_and_earliest_retry_are_independent() {
        for (value, expected) in [
            (None, 300),
            (Some("0"), 300),
            (Some("100000"), 86_400),
            (Some("12"), 12),
        ] {
            assert_eq!(full_interval(value), expected);
        }
        let mut next = Next::new(100);
        next.include(None);
        assert_eq!(next.due, None);
        next.include(Some(111));
        next.include(Some(112));
        assert_eq!(next.due, Some(111));
        next.retry();
        assert_eq!(next.due, Some(102));
    }

    #[test]
    fn only_future_deadlines_in_this_scope_are_restored() {
        let db = crate::store::unfenced_schema();
        db.execute_batch(
            r#"INSERT INTO settings VALUES
            ('ours','past','{"due":10}',1,'0'),
            ('ours','next','{"due":20}',1,'0'),
            ('ours','later','{"due":40}',1,'0'),
            ('ours','unset','{}',1,'0'),
            ('theirs','other','{"due":11}',1,'0');"#,
        )
        .unwrap();
        assert_eq!(persisted_due(&db, "ours", 10).unwrap(), Some(20));
        assert_eq!(persisted_due(&db, "ours", 40).unwrap(), None);
    }
}
