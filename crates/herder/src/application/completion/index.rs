//! Finds the few outbox rows that still need work without reading all the settled ones.
//!
//! Settled rows stay for the receipt tools, 18 MB of them on the live owner after two weeks, and
//! the delivery loop looked through every one of them twice in two seconds.
use rusqlite::Connection;

/// Rows a delivery pass can act on: open ones, and refused ones whose parent may still need a
/// notice. An unreadable row is never sent, so it is not one of them.
macro_rules! live {
    () => {
        "CASE WHEN json_valid(value_json) THEN json_extract(value_json,'$.finished') IS NOT 1
              OR json_extract(value_json,'$.receipt.outcome') IS 'unsupported' ELSE 0 END"
    };
}
macro_rules! child {
    () => {
        "CASE WHEN json_valid(value_json) THEN json_extract(value_json,'$.item.child') END"
    };
}

/// The scope is spelled out: SQLite uses a partial index only for a query that names its condition.
pub(super) const LIVE_ROWS: &str = concat!(
    "SELECT setting_key,value_json FROM settings WHERE scope='completion-outbox-v1' AND ", live!(),
    "=1 ORDER BY setting_key"
);
pub(super) const CHILD_KEYS: &str = concat!(
    "SELECT setting_key FROM settings WHERE scope='completion-outbox-v1' AND ", child!(),
    "=?1 ORDER BY updated_at DESC, setting_key"
);

/// Optional: without the indexes the same queries read the whole outbox. Their names are outside
/// the schema fence of older builds, like that of the receipt index.
pub(crate) fn index_outbox(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(concat!(
        "CREATE INDEX IF NOT EXISTS sqliteHerder_outbox_live ON settings(scope,", live!(),
        ",setting_key) WHERE scope='completion-outbox-v1';
         CREATE INDEX IF NOT EXISTS sqliteHerder_outbox_child ON settings(scope,", child!(),
        ",updated_at DESC,setting_key) WHERE scope='completion-outbox-v1'"
    ))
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
    fn settled_rows_cost_the_readers_of_the_outbox_nothing() {
        let writer = Writer::temporary().unwrap();
        let db = writer.connection();
        insert(db, "open", false, Value::Null);
        insert(db, "refused", true, json!({"outcome":"unsupported"}));
        put(db, "broken", "{");
        for row in 0..500 {
            insert(db, &format!("settled-{row}"), true, json!({"outcome":"delivered"}));
        }
        let steps = Arc::new(AtomicU64::new(0));
        let count = steps.clone();
        db.progress_handler(1, Some(move || { count.fetch_add(1, Ordering::Relaxed); false })).unwrap();
        let slow = answers(db);
        let without = steps.swap(0, Ordering::Relaxed);
        assert_eq!((&slow["pending"], &slow["overdue"]), (&json!(["open"]), &json!(["refused", "open"])));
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
