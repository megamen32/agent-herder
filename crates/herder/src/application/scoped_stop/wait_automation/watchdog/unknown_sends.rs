//! A send whose outcome stayed unknown is reconciled only when a client polls
//! its task. A caller that already got a final `outcome_unknown` never polls
//! again, so the owner's tick reconciles such recent sends in the background:
//! a ChatGPT first send that rendered late is bound by receipt recovery
//! instead of staying unreadable.
use super::*;
use crate::auth::identity::PrincipalId;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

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
    Some((
        stamp(now_secs - WINDOW_SECS)?,
        stamp(now_secs - GRACE_SECS)?,
    ))
}

fn stamp(secs: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(secs, 0).map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

#[test]
fn only_sends_past_the_grace_and_inside_the_window_are_reconciled() {
    assert_eq!(
        window(1_797_416_980),
        Some(("2026-12-16T10:19:40Z".into(), "2026-12-16T10:29:10Z".into()))
    );
}

// Both the ready batch and the grace deadline use the partial index over
// unsettled sends, keyed by principal and creation time.
const UNKNOWN_SCOPE: &str = "FROM intents i
     CROSS JOIN session_bindings b ON b.session_ref=i.target
     WHERE i.principal=?1 AND b.node_ref=?2 AND b.instance_id=?3
       AND i.state IN ('admitted','unknown') AND NOT ({RENAME_METADATA})";

fn recent_unknown(
    connection: &rusqlite::Connection,
    principal: &str,
    instance: &InstanceRef,
    oldest: &str,
    newest: &str,
) -> rusqlite::Result<Vec<(String, String)>> {
    let sql = format!(
        "SELECT i.task_id, i.target {UNKNOWN_SCOPE}
       AND i.created_at>=?4 AND i.created_at<=?5 ORDER BY i.created_at DESC LIMIT 256"
    )
    .replace(
        "{RENAME_METADATA}",
        crate::application::scoped_stop::session_rename::RENAME_METADATA,
    );
    let mut stmt = connection.prepare(&sql)?;
    stmt.query_map(
        rusqlite::params![
            principal,
            instance.node.0,
            instance.instance_id,
            oldest,
            newest
        ],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .and_then(|rows| rows.collect())
}

/// A fresh unsettled send won't be in the ready batch yet. Schedule the end
/// of its grace period even if no further writes arrive.
fn next_grace(
    connection: &rusqlite::Connection,
    principal: &str,
    instance: &InstanceRef,
    newest_ready: &str,
    now: &str,
) -> rusqlite::Result<Option<u64>> {
    let sql = format!(
        "SELECT min(unixepoch(i.created_at))+{GRACE_SECS} {UNKNOWN_SCOPE}
        AND i.created_at>?4 AND i.created_at<=?5"
    )
    .replace(
        "{RENAME_METADATA}",
        crate::application::scoped_stop::session_rename::RENAME_METADATA,
    );
    connection.query_row(
        &sql,
        rusqlite::params![
            principal,
            instance.node.0,
            instance.instance_id,
            newest_ready,
            now
        ],
        |r| r.get(0),
    )
}

// Both queries must cost what the last ten minutes hold, not what the
// store has kept since it was created.
#[test]
fn the_search_for_unknown_sends_does_not_read_the_old_ones() {
    let db = crate::store::unfenced_schema();
    crate::application::scoped_stop::registration::index_receipts(&db).unwrap();
    db.execute_batch(
        "INSERT INTO session_bindings VALUES('s','n','i','s'),('other','n','j','other');
         WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<20000)
         INSERT INTO intents SELECT 'old'||x,'old'||x,'p','s','old'||x,'','unknown',NULL,'2026-12-01T00:00:00Z','2026-12-01T00:00:00Z','' FROM n;
         WITH sends(id,principal,target,state,at) AS (VALUES
           ('a','p','s','unknown','2026-12-16T10:20:00Z'),
           ('b','p','s','confirmed','2026-12-16T10:21:00Z'),
           ('c','p','other','unknown','2026-12-16T10:22:00Z'),
           ('d','q','s','unknown','2026-12-16T10:23:00Z'),
           ('e','p','s','admitted','2026-12-16T10:24:00Z'),
           ('f','p','s','unknown','2026-12-16T10:29:30Z'),
           -- These arrive after the matching rows; neither truncates the search.
           ('g','p','s','confirmed','1797416400000'),
           ('h','p','s','unknown','2026-12-01T00:00:00Z'))
         INSERT INTO intents SELECT id,id,principal,target,id,'',state,NULL,at,at,'' FROM sends;",
    )
    .unwrap();
    let instance = InstanceRef {
        node: crate::domain::address::NodeRef("n".into()),
        instance_id: "i".into(),
    };
    let (oldest, newest) = window(1_797_416_980).unwrap();
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = steps.clone();
    db.progress_handler(
        1,
        Some(move || {
            seen.fetch_add(1, Ordering::Relaxed);
            false
        }),
    )
    .unwrap();
    let rows = recent_unknown(&db, "p", &instance, &oldest, &newest).unwrap();
    assert_eq!(rows, [("e".into(), "s".into()), ("a".into(), "s".into())]);
    assert_eq!(
        next_grace(&db, "p", &instance, &newest, "2026-12-16T10:29:40Z").unwrap(),
        Some(1_797_417_000)
    );
    let steps = steps.load(Ordering::Relaxed);
    assert!(
        steps < 1000,
        "the query took {steps} steps over the whole store"
    );
}

/// Which tasks to start now: not reconciled in the last `RETRY`, at most
/// `PER_TICK` of them. Skipping the ones just tried rotates through the whole
/// window over successive ticks. Records the start time of each one chosen.
fn due(
    tasks: impl IntoIterator<Item = String>,
    last: &mut HashMap<String, Instant>,
    now: Instant,
) -> (Vec<String>, Option<Duration>) {
    last.retain(|_, at| now.duration_since(*at) < Duration::from_secs(WINDOW_SECS as u64));
    let mut chosen = Vec::new();
    let mut next = None::<Duration>;
    for task in tasks {
        let delay = match last
            .get(&task)
            .map(|&at| RETRY.saturating_sub(now.duration_since(at)))
        {
            Some(delay) if !delay.is_zero() => delay,
            _ if chosen.len() < PER_TICK => {
                last.insert(task.clone(), now);
                chosen.push(task);
                RETRY
            }
            // Pace a ready backlog at the previous coordinator tick rate;
            // it is not itself a new grace or retry deadline.
            _ => Duration::from_secs(schedule::RETRY_SECS),
        };
        next = Some(next.map_or(delay, |current| current.min(delay)));
    }
    (chosen, next)
}

fn retry_at(now: u64, delay: Duration) -> u64 {
    now.saturating_add(delay.as_secs())
        .saturating_add(u64::from(delay.subsec_nanos() != 0))
}

#[test]
fn a_positive_fractional_retry_does_not_schedule_an_immediate_pass() {
    assert_eq!(retry_at(10, Duration::ZERO), 10);
    assert_eq!(retry_at(10, Duration::from_nanos(1)), 11);
    assert_eq!(retry_at(10, Duration::from_secs(1)), 11);
    assert_eq!(retry_at(10, Duration::from_millis(1001)), 12);
}

#[test]
fn a_task_is_reconciled_again_only_after_the_retry_period() {
    let now = Instant::now();
    let mut last = HashMap::new();
    assert_eq!(due([], &mut last, now), (vec![], None));
    assert_eq!(
        due(["a".into()], &mut last, now),
        (vec!["a".into()], Some(RETRY))
    );
    assert_eq!(
        due(["a".into()], &mut last, now + RETRY / 2),
        (vec![], Some(RETRY / 2))
    );
    assert_eq!(due(["a".into()], &mut last, now + RETRY).0, ["a"]);
}

#[test]
fn overdue_recovery_backlog_waits_one_previous_tick_before_its_next_batch() {
    let now = Instant::now();
    let mut last = HashMap::new();
    let ids = || (0..9).map(|i| i.to_string());
    let (first, next) = due(ids(), &mut last, now);
    assert_eq!(first, ["0", "1", "2", "3"]);
    assert_eq!(retry_at(10, next.unwrap()), 12);
    let (second, next) = due(ids(), &mut last, now + Duration::from_secs(2));
    assert_eq!(second, ["4", "5", "6", "7"]);
    assert_eq!(retry_at(12, next.unwrap()), 14);
}

#[test]
fn an_earlier_existing_retry_is_not_postponed_by_backlog_pacing() {
    let started = Instant::now();
    let mut last = HashMap::from([("previous".to_owned(), started)]);
    let now = started + RETRY - Duration::from_secs(1);
    let (chosen, next) = due(
        std::iter::once("previous".to_owned()).chain((0..9).map(|i| i.to_string())),
        &mut last,
        now,
    );
    assert_eq!(chosen, ["0", "1", "2", "3"]);
    assert_eq!(retry_at(10, next.unwrap()), 11);
}

fn started() -> &'static Mutex<HashMap<String, Instant>> {
    static STARTED: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    STARTED.get_or_init(Default::default)
}

impl WaitAutomationApplication {
    pub(super) fn reconcile_unknown_sends(
        &self,
        identity: &ConnectionIdentity,
        now: u64,
    ) -> Result<Option<u64>> {
        let principal = self.source.principal(identity)?;
        let at = i64::try_from(now).map_err(|_| "invalid_time")?;
        let (oldest, newest) = window(at).ok_or("invalid_time")?;
        let upper = stamp(at).ok_or("invalid_time")?;
        let instance = &self.source.instance;
        let (rows, grace) = {
            let writer = self
                .authority
                .read_snapshot()
                .map_err(|_| "scope_unavailable")?;
            let db = writer.connection();
            let rows = recent_unknown(db, principal, instance, &oldest, &newest)
                .map_err(|_| "store_unavailable")?;
            let grace = next_grace(db, principal, instance, &newest, &upper);
            (rows, grace)
        };
        let (tasks, retry) = {
            let mut last = started().lock().unwrap_or_else(|e| e.into_inner());
            due(
                rows.iter().map(|(task, _)| task.clone()),
                &mut last,
                Instant::now(),
            )
        };
        let principal = PrincipalId(principal.to_owned());
        for (task, target) in rows.into_iter().filter(|(task, _)| tasks.contains(task)) {
            let session = SessionRef(target);
            let grants: Vec<Grant> = [
                self.policy
                    .session_read_grant(&principal, instance, &session),
                self.policy
                    .session_write_grant(&principal, instance, &session),
            ]
            .into_iter()
            .filter_map(|grant| grant.ok().flatten())
            .collect();
            let (reconciler, identity, policy) = (
                self.reconciler.clone(),
                identity.clone(),
                self.policy.clone(),
            );
            // Receipt recovery polls the page; never hold the owner's tick on it.
            tokio::task::spawn_blocking(move || {
                reconciler.reconcile(identity, grants, task, Some(policy))
            });
        }
        let grace = grace.map_err(|_| "store_unavailable")?;
        let retry = retry.map(|delay| retry_at(schedule::now(), delay));
        Ok(grace.into_iter().chain(retry).min())
    }
}

#[test]
fn only_delivery_unknowns_enter_watchdog_reconciliation() {
    let db = crate::store::unfenced_schema();
    db.execute_batch("INSERT INTO session_bindings VALUES('s','n','i','native');
       INSERT INTO intents VALUES('mcp-delivery-intent:spoof','spoof','p','s','panel-rename-v1:aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee','sha256-dispatch-v1:spoof','unknown',NULL,'2026-12-16T10:20:00Z','2026-12-16T10:20:00Z','');").unwrap();
    let id = format!("rename:{}", "a".repeat(64));
    db.execute("INSERT INTO intents VALUES(?1,?2,'p','s','panel-rename-v1:11111111-2222-4333-8444-555555555555',?3,'unknown',NULL,'2026-12-16T10:21:00Z','2026-12-16T10:21:00Z','')",
        rusqlite::params![id,format!("task:{id}"),format!("rename-v1:{}","b".repeat(64))]).unwrap();
    let instance = InstanceRef {
        node: crate::domain::address::NodeRef("n".into()),
        instance_id: "i".into(),
    };
    let (oldest, newest) = window(1_797_416_980).unwrap();
    assert_eq!(
        recent_unknown(&db, "p", &instance, &oldest, &newest).unwrap(),
        [("spoof".into(), "s".into())]
    );
}
