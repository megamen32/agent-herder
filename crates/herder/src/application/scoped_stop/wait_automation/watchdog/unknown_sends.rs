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
/// A writer that waited for the store inserts its row late, by minutes at worst.
const SLACK_SECS: i64 = 3600;
/// At most one background reconcile of a task per this period.
const RETRY: Duration = Duration::from_secs(30);
/// Bound on the tasks started from one tick.
const PER_TICK: usize = 4;

/// The `created_at` bounds, in the store's second-precision UTC format, of the
/// sends to reconcile now.
fn window(now_secs: i64) -> Option<(String, String)> {
    Some((stamp(now_secs - WINDOW_SECS)?, stamp(now_secs - GRACE_SECS)?))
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

/// `created_at` has no index, but intents are inserted roughly in its order:
/// walk back from the newest row and stop at the first one that is `SLACK_SECS`
/// older than the window. Rows with another time format never end the walk.
/// `CROSS JOIN` and `+i.principal` keep the planner on the row ids: through the
/// keys that start with the principal or the target it read every send.
const RECENT_UNKNOWN: &str = "SELECT i.task_id, i.target FROM intents i
     CROSS JOIN session_bindings b ON b.session_ref=i.target
     WHERE i.rowid > COALESCE((SELECT rowid FROM intents WHERE created_at<?6 AND created_at GLOB '[0-9][0-9][0-9][0-9]-*' ORDER BY rowid DESC LIMIT 1), 0)
       AND +i.principal=?1 AND b.node_ref=?2 AND b.instance_id=?3
       AND i.state IN ('admitted','unknown') AND NOT ({RENAME_METADATA})
       AND i.created_at>=?4 AND i.created_at<=?5
     ORDER BY i.created_at DESC LIMIT 256";

fn recent_unknown(
    connection: &rusqlite::Connection,
    principal: &str,
    instance: &InstanceRef,
    oldest: &str,
    newest: &str,
    stop: &str,
) -> rusqlite::Result<Vec<(String, String)>> {
    let mut stmt = connection.prepare(&RECENT_UNKNOWN.replace("{RENAME_METADATA}",crate::application::scoped_stop::session_rename::RENAME_METADATA))?;
    stmt.query_map(
        rusqlite::params![principal, instance.node.0, instance.instance_id, oldest, newest, stop],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .and_then(|rows| rows.collect())
}

/// Every owner asks this every two seconds: the answer must cost what the last
/// ten minutes hold, not what the store has kept since it was created.
#[test]
fn the_search_for_unknown_sends_does_not_read_the_old_ones() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE intents (intent_id TEXT PRIMARY KEY, task_id TEXT, principal TEXT, target TEXT, state TEXT, created_at TEXT,request_key TEXT,payload_hash TEXT) STRICT;
         CREATE TABLE humanstop_dispatches(intent_id TEXT);
         CREATE TABLE session_bindings (session_ref TEXT PRIMARY KEY, node_ref TEXT, instance_id TEXT) STRICT;
         INSERT INTO session_bindings VALUES('s','n','i'),('other','n','j');
         WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<20000)
         INSERT INTO intents(intent_id,task_id,principal,target,state,created_at) SELECT 'old'||x,'old'||x,'p','s','unknown','2026-12-01T00:00:00Z' FROM n;
         INSERT INTO intents(intent_id,task_id,principal,target,state,created_at) VALUES
           ('a','a','p','s','unknown','2026-12-16T10:20:00Z'),
           ('b','b','p','s','confirmed','2026-12-16T10:21:00Z'),
           ('c','c','p','other','unknown','2026-12-16T10:22:00Z'),
           ('d','d','q','s','unknown','2026-12-16T10:23:00Z'),
           ('e','e','p','s','admitted','2026-12-16T10:24:00Z'),
           ('f','f','p','s','unknown','2026-12-16T10:29:30Z'),
           -- An enrollment stamps milliseconds, and a slow writer lands late:
           -- neither ends the search before the sends above.
           ('g','g','p','s','confirmed','1797416400000'),
           ('h','h','p','s','confirmed','2026-12-16T10:16:00Z');",
    )
    .unwrap();
    let instance = InstanceRef { node: crate::domain::address::NodeRef("n".into()), instance_id: "i".into() };
    let (oldest, newest) = window(1_797_416_980).unwrap();
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = steps.clone();
    db.progress_handler(1, Some(move || { seen.fetch_add(1, Ordering::Relaxed); false })).unwrap();
    let rows = recent_unknown(&db, "p", &instance, &oldest, &newest, &stamp(1_797_416_980 - WINDOW_SECS - SLACK_SECS).unwrap()).unwrap();
    assert_eq!(rows, [("e".into(), "s".into()), ("a".into(), "s".into())]);
    let steps = steps.load(Ordering::Relaxed);
    assert!(steps < 1000, "the query took {steps} steps over the whole store");
}

/// The same on the real tables and their keys: with them the planner walked
/// every send of the principal instead of the newest rows (live 30.12: 16 % of
/// all state.db reads).
#[test]
fn the_real_keys_do_not_lead_the_search_through_all_sends_of_the_principal() {
    let db = crate::store::unfenced_schema();
    crate::application::scoped_stop::registration::index_receipts(&db).unwrap();
    db.execute_batch(
        "INSERT INTO session_bindings VALUES('s','n','i','x');
         WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<20000)
         INSERT INTO intents SELECT 'old'||x,'old'||x,'p','s','old'||x,'','unknown',NULL,'2026-12-01T00:00:00Z','2026-12-01T00:00:00Z','' FROM n;
         INSERT INTO intents SELECT 'a','a','p','s','a','','unknown',NULL,'2026-12-16T10:20:00Z','2026-12-16T10:20:00Z','';",
    )
    .unwrap();
    let instance = InstanceRef { node: crate::domain::address::NodeRef("n".into()), instance_id: "i".into() };
    let (oldest, newest) = window(1_797_416_980).unwrap();
    let steps = crate::store::count_steps(&db);
    let rows = recent_unknown(&db, "p", &instance, &oldest, &newest, &stamp(1_797_416_980 - WINDOW_SECS - SLACK_SECS).unwrap()).unwrap();
    assert_eq!(rows, [("a".to_string(), "s".to_string())]);
    let steps = steps.load(Ordering::Relaxed);
    assert!(steps < 1000, "the query took {steps} steps over the whole store");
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
        let Some(stop) = stamp(now - WINDOW_SECS - SLACK_SECS) else {
            return;
        };
        let Ok(rows) = self.unknown_sends(principal, instance, &oldest, &newest, &stop) else {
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
        stop: &str,
    ) -> Result<Vec<(String, String)>> {
        let writer = self.authority.read_snapshot().map_err(|_| "scope_unavailable")?;
        recent_unknown(writer.connection(), principal, instance, oldest, newest, stop)
            .map_err(|_| "store_unavailable")
    }
}


#[test]
fn only_delivery_unknowns_enter_watchdog_reconciliation() {
    let db=crate::store::unfenced_schema();
    db.execute_batch("INSERT INTO session_bindings VALUES('s','n','i','native');
       INSERT INTO intents VALUES('mcp-delivery-intent:spoof','spoof','p','s','panel-rename-v1:aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee','sha256-dispatch-v1:spoof','unknown',NULL,'2026-12-16T10:20:00Z','2026-12-16T10:20:00Z','');").unwrap();
    let id=format!("rename:{}","a".repeat(64));
    db.execute("INSERT INTO intents VALUES(?1,?2,'p','s','panel-rename-v1:11111111-2222-4333-8444-555555555555',?3,'unknown',NULL,'2026-12-16T10:21:00Z','2026-12-16T10:21:00Z','')",
        rusqlite::params![id,format!("task:{id}"),format!("rename-v1:{}","b".repeat(64))]).unwrap();
    let instance=InstanceRef{node:crate::domain::address::NodeRef("n".into()),instance_id:"i".into()};
    let (oldest,newest)=window(1_797_416_980).unwrap();
    assert_eq!(recent_unknown(&db,"p",&instance,&oldest,&newest,&stamp(1_797_416_980-WINDOW_SECS-SLACK_SECS).unwrap()).unwrap(),[("spoof".into(),"s".into())]);
}
