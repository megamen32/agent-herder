//! Finds the few outbox rows that still need work without reading all the settled ones.
//!
//! Settled rows stay for the receipt tools, 18 MB of them on the live owner after two weeks, and
//! the delivery loop looked through every one of them twice in two seconds.
use rusqlite::Connection;

// Keep the predicates identical in the partial indexes and their queries.
// CASE guards JSON extraction even if the store contains a damaged row.
macro_rules! unfinished {
    () => {
        "CASE WHEN json_valid(value_json) THEN json_extract(value_json,'$.finished') IS NOT 1 ELSE 0 END"
    };
}
macro_rules! notifiable {
    () => {
        "CASE WHEN json_valid(value_json) THEN
            (json_extract(value_json,'$.finished') IS NOT 1
                OR json_extract(value_json,'$.receipt.outcome') IS 'unsupported')
            AND json_extract(value_json,'$.bundle_missing') IS NOT 1 ELSE 0 END"
    };
}
macro_rules! ready_at {
    () => {
        "CASE WHEN json_valid(value_json) THEN json_extract(value_json,'$.ready_at') END"
    };
}
macro_rules! created_at {
    () => {
        "CASE WHEN json_valid(value_json) THEN
            COALESCE(json_extract(value_json,'$.created_at'),json_extract(value_json,'$.attempt_log[0].started_at')) END"
    };
}
macro_rules! child {
    () => {
        "CASE WHEN json_valid(value_json) THEN json_extract(value_json,'$.item.child') END"
    };
}

// The unary plus preserves key order but prevents the planner from picking
// the primary key just to satisfy ORDER BY and scanning the whole scope.
pub(super) const READY_ROWS: &str = concat!(
    "SELECT setting_key,value_json FROM settings WHERE scope='completion-outbox-v1' AND ",
    unfinished!(), "=1 AND ", ready_at!(), "<=?1 ORDER BY +setting_key"
);
pub(super) const OVERDUE_ROWS: &str = concat!(
    "SELECT setting_key,value_json FROM settings WHERE scope='completion-outbox-v1' AND ",
    notifiable!(), "=1 AND ", created_at!(), "<=?1 ORDER BY +setting_key"
);
macro_rules! parent {
    () => {
        "CASE WHEN json_valid(value_json) THEN json_extract(value_json,'$.item.parent') END"
    };
}
macro_rules! scoped_endpoint {
    ($reference:expr) => {
        concat!("EXISTS(SELECT 1 FROM session_bindings b
            JOIN lineage l ON l.session_ref=b.session_ref
            JOIN humanstop_sessions h ON h.session_ref=b.session_ref
            WHERE b.session_ref=", $reference,
            " AND l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3
              AND h.authority_generation=?4)")
    };
}
// Scope the candidate budget before LIMIT. These binding checks only filter
// candidates; the caller must still prove both canonical grants independently.
pub(super) const WAIT_ROWS: &str = concat!(
    "SELECT setting_key,value_json FROM settings WHERE scope='completion-outbox-v1' AND ",
    unfinished!(), "=1 AND ", scoped_endpoint!(child!()), " AND ", scoped_endpoint!(parent!()),
    " ORDER BY ", ready_at!(), " LIMIT ?5"
);
// Malformed JSON cannot establish even a child scope. Report only incomplete,
// never the row or reason. Scoped children with a missing/refused parent
// also prevent a complete snapshot, without exhausting the visible row budget.
pub(super) const WAIT_INCOMPLETE: &str = concat!(
    "SELECT EXISTS(SELECT 1 FROM settings WHERE scope='completion-outbox-v1' AND
      (NOT json_valid(value_json) OR (", unfinished!(), "=1 AND (",
    child!(), " IS NULL OR (", scoped_endpoint!(child!()), " AND NOT ", scoped_endpoint!(parent!()), ")))))"
);
// For scheduling, the time bound covers every possible deadline. Keep the two
// arms disjoint while reusing the existing ready and overdue partial indexes.
pub(super) const LIVE_ROWS: &str = concat!(
    "SELECT setting_key,value_json FROM settings WHERE scope='completion-outbox-v1' AND ",
    unfinished!(), "=1 AND ", ready_at!(), "<=?1 UNION ALL ",
    "SELECT setting_key,value_json FROM settings WHERE scope='completion-outbox-v1' AND ",
    notifiable!(), "=1 AND ", created_at!(), "<=?1 AND ", unfinished!(), "=0"
);
pub(super) const CHILD_ROWS: &str = concat!(
    "SELECT setting_key,value_json FROM settings WHERE scope='completion-outbox-v1' AND ", child!(),
    "=?1 ORDER BY updated_at DESC, setting_key"
);

// JSON1 represents unsigned integers above SQLite's signed range as REAL.
// The SQL bound is a prefilter; the decoded u64 still decides eligibility.
pub(super) fn time_bound(time: u64) -> rusqlite::types::Value {
    use rusqlite::types::Value;
    match i64::try_from(time) {
        Ok(time) => Value::Integer(time),
        Err(_) => Value::Real(time as f64),
    }
}

/// For zero timeout, even a future creation time is overdue by the
/// saturating age check. Otherwise do not query when no age can qualify.
pub(super) fn notice_cutoff(now: u64, timeout: u64) -> Option<u64> {
    if timeout == 0 { Some(u64::MAX) } else { now.checked_sub(timeout) }
}

/// Optional: readers keep working without the indexes. Their names are
/// outside the schema fence of older builds, like that of the receipt index.
pub(crate) fn index_outbox(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(concat!(
        "CREATE INDEX IF NOT EXISTS sqliteHerder_outbox_ready ON settings(scope,",
        ready_at!(), ") WHERE scope='completion-outbox-v1' AND ", unfinished!(), "=1;
         CREATE INDEX IF NOT EXISTS sqliteHerder_outbox_overdue ON settings(scope,",
        created_at!(), ") WHERE scope='completion-outbox-v1' AND ", notifiable!(), "=1;
         CREATE INDEX IF NOT EXISTS sqliteHerder_outbox_child ON settings(scope,", child!(),
        ",updated_at DESC,setting_key) WHERE scope='completion-outbox-v1'"
    ))?;
    super::discovery::index_callback_discovery(db)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{application::completion::{deliver::overdue_notice_items, outbox_for_child, outbox_key, pending, types::SCOPE}, store::Writer};
    use serde_json::{Value, json};
    use std::sync::{Arc, atomic::{AtomicU64, Ordering}};

    fn insert(db: &Connection, child: &str, finished: bool, receipt: Value) {
        let key = outbox_key(child, "turn");
        let row = json!({"item":{"child":child,"parent":"claude-web:parent","event_id":"turn","request_key":key,
            "payload":{"text":"x".repeat(2_000)}},"created_at":1,"attempts":1,"ready_at":0,"finished":finished,"receipt":receipt});
        put(db, &key, &row.to_string());
    }

    fn put(db: &Connection, key: &str, raw: &str) {
        db.execute("INSERT INTO settings VALUES(?1,?2,?3,1,'1')", [SCOPE, key, raw]).unwrap();
    }

    /// What the three readers of the outbox answer.
    fn answers(db: &Connection) -> Value {
        let children = |items: Vec<crate::application::completion::OutboxItem>|
            items.into_iter().map(|item| item.child.0).collect::<Vec<_>>();
        json!({"pending": children(pending(db, 10).unwrap()), "overdue": children(overdue_notice_items(db, 10, 1).unwrap()),
            "child": outbox_for_child(db, "refused").unwrap(), "nobody": outbox_for_child(db, "nobody").unwrap()})
    }

    #[test]
    fn notice_cutoff_matches_saturating_age() {
        assert_eq!(notice_cutoff(10, 0), Some(u64::MAX));
        assert_eq!(notice_cutoff(10, 3), Some(7));
        assert_eq!(notice_cutoff(10, 10), Some(0));
        assert_eq!(notice_cutoff(10, 11), None);
    }

    #[test]
    fn time_bounds_preserve_the_signed_range_and_allow_larger_json_integers() {
        use rusqlite::types::Value;
        assert_eq!(time_bound(i64::MAX as u64), Value::Integer(i64::MAX));
        assert_eq!(time_bound(u64::MAX), Value::Real(u64::MAX as f64));
    }

    #[test]
    fn outbox_readers_skip_settled_receipts_and_future_work() {
        let writer = Writer::temporary().unwrap();
        let db = writer.connection();
        insert(db, "open", false, Value::Null);
        insert(db, "refused", true, json!({"outcome":"unsupported"}));
        put(db, "broken", "{");
        let key = outbox_key("legacy", "turn");
        put(db, &key, &json!({"item":{"child":"legacy","parent":"claude-web:parent","event_id":"turn","request_key":key,"payload":{}},
            "attempts":1,"ready_at":11,"finished":false,
            "attempt_log":[{"attempt":1,"started_at":9,"finished_at":9,"outcome":"failed"}]}).to_string());
        for row in 0..500 {
            insert(db, &format!("settled-{row}"), true, json!({"outcome":"delivered"}));
            let child = format!("future-{row}");
            let key = outbox_key(&child, "turn");
            put(db, &key, &json!({"item":{"child":child,"parent":"claude-web:parent","event_id":"turn","request_key":key,"payload":{}},
                "created_at":11,"attempts":0,"ready_at":11,"finished":false}).to_string());
        }
        let steps = Arc::new(AtomicU64::new(0));
        let count = steps.clone();
        db.progress_handler(1, Some(move || { count.fetch_add(1, Ordering::Relaxed); false })).unwrap();
        let slow = answers(db);
        let without = steps.swap(0, Ordering::Relaxed);
        assert_eq!(slow["pending"], json!(["open"]));
        let mut overdue = slow["overdue"].as_array().unwrap().clone();
        overdue.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        assert_eq!(overdue, vec![json!("legacy"), json!("open"), json!("refused")]);
        assert_eq!((slow["child"].as_array().unwrap().len(), &slow["nobody"]), (1, &json!([])));

        index_outbox(db).unwrap();
        steps.store(0, Ordering::Relaxed);
        assert_eq!(answers(db), slow);
        let with = steps.load(Ordering::Relaxed);
        assert!(with * 10 < without, "{with} steps with the index, {without} without");
        // A row that is settled later leaves the index by itself.
        db.execute("UPDATE settings SET value_json=json_set(value_json,'$.finished',json('true')) WHERE setting_key=?1",
            [outbox_key("open", "turn")]).unwrap();
        assert_eq!(answers(db)["pending"], json!([]));
    }
}
