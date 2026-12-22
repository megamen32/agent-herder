//! The registered sessions a tick may look at, straight from the store.
use rusqlite::Connection;

/// Sessions of one owner whose next look is due, with whether a delivery of
/// theirs is pending. `$SENT` tells whether the session was ever sent to.
const DUE: &str = "SELECT b.session_ref, json_extract(s.value_json,'$.pending') IS NOT NULL
     FROM session_bindings b
     JOIN lineage l USING(session_ref) JOIN humanstop_sessions h USING(session_ref)
     LEFT JOIN settings s ON s.scope=?5 AND s.setting_key=b.session_ref
     WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3
       AND h.authority_generation=?4
       AND COALESCE(json_extract(s.value_json,'$.due'),0)<=?6
       AND $SENT
     ORDER BY b.session_ref";
/// One seek per session, for a store with the index on `target`.
const SENT_BY_INDEX: &str = "EXISTS(SELECT 1 FROM intents i WHERE i.target=b.session_ref AND i.principal=?1
       AND i.state IN ('dispatching','admitted','confirmed','unknown'))";
/// One pass over all intents: without the index, a seek per session would be one pass each.
const SENT_BY_SCAN: &str = "b.session_ref IN (SELECT target FROM intents WHERE principal=?1
       AND state IN ('dispatching','admitted','confirmed','unknown'))";

fn due_query(indexed: bool) -> String {
    DUE.replace("$SENT", if indexed { SENT_BY_INDEX } else { SENT_BY_SCAN })
}

pub(super) struct Owner<'a> {
    pub(super) principal: &'a str,
    pub(super) node: &'a str,
    pub(super) instance: &'a str,
    pub(super) generation: &'a str,
}

pub(super) fn due(db: &Connection, owner: &Owner<'_>, scope: &str, now: i64) -> rusqlite::Result<Vec<(String, bool)>> {
    let mut stmt = db.prepare(&due_query(crate::store::has_intents_target(db)?))?;
    stmt.query_map(
        rusqlite::params![owner.principal, owner.node, owner.instance, owner.generation, scope, now],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?
    .collect()
}

/// Asked every two seconds per owner: the cost is one seek per session, not
/// a pass over everything that was ever sent.
#[test]
fn the_index_answers_the_same_without_reading_every_intent() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE intents (intent_id TEXT PRIMARY KEY, principal TEXT, target TEXT, state TEXT) STRICT;
         CREATE TABLE session_bindings (session_ref TEXT PRIMARY KEY, node_ref TEXT, instance_id TEXT) STRICT;
         CREATE TABLE lineage (session_ref TEXT PRIMARY KEY, creator_ref TEXT) STRICT;
         CREATE TABLE humanstop_sessions (session_ref TEXT PRIMARY KEY, authority_generation TEXT) STRICT;
         CREATE TABLE settings (scope TEXT, setting_key TEXT, value_json TEXT, PRIMARY KEY(scope, setting_key)) STRICT;
         INSERT INTO session_bindings VALUES('due','n','i'),('later','n','i'),('pending','n','i'),('silent','n','i'),('refused','n','i'),('foreign','n','j');
         INSERT INTO lineage SELECT session_ref,'p' FROM session_bindings;
         INSERT INTO humanstop_sessions SELECT session_ref,'g' FROM session_bindings;
         INSERT INTO settings VALUES('stall','later','{\"due\":11}'),('stall','pending','{\"due\":10,\"pending\":\"k\"}');
         WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<20000)
         INSERT INTO intents SELECT 'old'||x,'p','gone'||(x%500),'confirmed' FROM n;
         INSERT INTO intents VALUES('a','p','due','confirmed'),('b','p','later','confirmed'),('c','p','pending','unknown'),
           ('d','p','refused','rejected'),('e','p','foreign','confirmed'),('f','q','silent','confirmed');",
    )
    .unwrap();
    let steps = Arc::new(AtomicUsize::new(0));
    let seen = steps.clone();
    db.progress_handler(1, Some(move || { seen.fetch_add(1, Ordering::Relaxed); false }));
    let owner = Owner { principal: "p", node: "n", instance: "i", generation: "g" };
    let ask = || {
        steps.store(0, Ordering::Relaxed);
        (due(&db, &owner, "stall", 10).unwrap(), steps.load(Ordering::Relaxed))
    };
    let expected = [("due".to_owned(), false), ("pending".to_owned(), true)];
    let (rows, scan) = ask();
    assert_eq!(rows, expected);
    assert!(scan > 20_000, "the store without the index is read whole: {scan} steps");
    db.execute_batch(crate::store::INTENTS_TARGET).unwrap();
    let (rows, steps) = ask();
    assert_eq!(rows, expected);
    assert!(steps < 1000, "the query took {steps} steps over the whole store");
}
