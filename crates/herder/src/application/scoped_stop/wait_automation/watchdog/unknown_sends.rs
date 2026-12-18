//! A send whose outcome stayed unknown is reconciled only when a client polls
//! its task. A caller that already got a final `outcome_unknown` never polls
//! again, so the owner's tick reconciles such recent sends in the background:
//! a ChatGPT first send that rendered late is bound by receipt recovery
//! instead of staying unreadable.
use super::*;
use crate::auth::identity::PrincipalId;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The client gets this long to reconcile its own send first.
const GRACE_SECS: i64 = 30;
/// Past this age an unknown send is left as it is.
const WINDOW_SECS: i64 = 600;
/// At most one background reconcile of a task per this period.
const RETRY: Duration = Duration::from_secs(30);
/// Bound on the tasks started from one tick.
const PER_TICK: usize = 4;

/// The `created_at` bounds, in the store's second-precision UTC format, of the
/// sends to reconcile now.
fn window(now_secs: i64) -> Option<(String, String)> {
    let at = |secs| {
        chrono::DateTime::from_timestamp(secs, 0)
            .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
    };
    Some((at(now_secs - WINDOW_SECS)?, at(now_secs - GRACE_SECS)?))
}

#[test]
fn only_sends_past_the_grace_and_inside_the_window_are_reconciled() {
    assert_eq!(
        window(1_797_416_980),
        Some(("2026-12-16T10:19:40Z".into(), "2026-12-16T10:29:10Z".into()))
    );
}

/// Which tasks to start now: not reconciled in the last `RETRY`, at most
/// `PER_TICK` of them. Skipping the ones just tried rotates through the whole
/// window over successive ticks. Records the start time of each one chosen.
fn due(tasks: Vec<String>, last: &mut HashMap<String, Instant>, now: Instant) -> Vec<String> {
    last.retain(|_, at| now.duration_since(*at) < Duration::from_secs(WINDOW_SECS as u64));
    let chosen: Vec<String> = tasks
        .into_iter()
        .filter(|task| last.get(task).is_none_or(|at| now.duration_since(*at) >= RETRY))
        .take(PER_TICK)
        .collect();
    for task in &chosen {
        last.insert(task.clone(), now);
    }
    chosen
}

#[test]
fn a_task_is_reconciled_again_only_after_the_retry_period() {
    let now = Instant::now();
    let mut last = HashMap::new();
    assert_eq!(due(vec!["a".into()], &mut last, now), ["a"]);
    assert!(due(vec!["a".into()], &mut last, now + RETRY / 2).is_empty());
    assert_eq!(due(vec!["a".into()], &mut last, now + RETRY), ["a"]);
    let many = (0..9).map(|i| i.to_string()).collect();
    assert_eq!(due(many, &mut HashMap::new(), now).len(), PER_TICK);
}

fn started() -> &'static Mutex<HashMap<String, Instant>> {
    static STARTED: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    STARTED.get_or_init(Default::default)
}

impl WaitAutomationApplication {
    pub(in super::super) fn reconcile_unknown_sends(&self, identity: &ConnectionIdentity) {
        let Ok(principal) = self.source.principal(identity) else {
            return;
        };
        let Some(now) = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
        else {
            return;
        };
        let Some((oldest, newest)) = window(now) else {
            return;
        };
        let instance = &self.source.instance;
        let Ok(rows) = self.unknown_sends(principal, instance, &oldest, &newest) else {
            return;
        };
        let tasks = {
            let mut last = started().lock().unwrap_or_else(|e| e.into_inner());
            due(rows.iter().map(|(task, _)| task.clone()).collect(), &mut last, Instant::now())
        };
        let principal = PrincipalId(principal.to_owned());
        for (task, target) in rows.into_iter().filter(|(task, _)| tasks.contains(task)) {
            let session = SessionRef(target);
            let grants: Vec<Grant> = [
                self.policy.session_read_grant(&principal, instance, &session),
                self.policy.session_write_grant(&principal, instance, &session),
            ]
            .into_iter()
            .filter_map(|grant| grant.ok().flatten())
            .collect();
            let (reconciler, identity, policy) =
                (self.reconciler.clone(), identity.clone(), self.policy.clone());
            // Receipt recovery polls the page; never hold the owner's tick on it.
            tokio::task::spawn_blocking(move || {
                reconciler.reconcile(identity, grants, task, Some(policy))
            });
        }
    }

    fn unknown_sends(
        &self,
        principal: &str,
        instance: &InstanceRef,
        oldest: &str,
        newest: &str,
    ) -> Result<Vec<(String, String)>> {
        let writer = self.authority.read_snapshot().map_err(|_| "scope_unavailable")?;
        let mut stmt = writer
            .connection()
            .prepare(
                "SELECT i.task_id, i.target FROM intents i
                 JOIN session_bindings b ON b.session_ref=i.target
                 WHERE i.principal=?1 AND b.node_ref=?2 AND b.instance_id=?3
                   AND i.state IN ('admitted','unknown')
                   AND i.created_at>=?4 AND i.created_at<=?5
                 ORDER BY i.created_at DESC LIMIT 256",
            )
            .map_err(|_| "store_unavailable")?;
        stmt.query_map(
            rusqlite::params![principal, instance.node.0, instance.instance_id, oldest, newest],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .and_then(|rows| rows.collect())
        .map_err(|_| "store_unavailable")
    }
}
