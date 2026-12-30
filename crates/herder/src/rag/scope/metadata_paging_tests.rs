use super::*;
use crate::domain::address::NodeRef;

fn instance() -> InstanceRef {
    InstanceRef {
        node: NodeRef("node".into()),
        instance_id: "instance".into(),
    }
}
fn fixture() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    // Exact registration key shape, foreign candidates and no member proof.
    // No transcript, owner profile or vector table is opened.
    db.execute_batch("CREATE TABLE session_bindings(
        session_ref TEXT PRIMARY KEY, node_ref TEXT NOT NULL, instance_id TEXT NOT NULL,
        native_session_id TEXT NOT NULL CHECK(length(native_session_id)>0),
        UNIQUE(node_ref,instance_id,native_session_id));
        CREATE TABLE lineage(session_ref TEXT PRIMARY KEY, creator_ref TEXT);
        CREATE TABLE humanstop_sessions(session_ref TEXT PRIMARY KEY,authority_generation TEXT);
        CREATE TABLE intents(request_key TEXT,native_receipt TEXT,payload_hash TEXT,principal TEXT,target TEXT,state TEXT);
        INSERT INTO session_bindings VALUES
        ('a','node','instance','a'),('c','node','instance','c'),('e','node','instance','e'),
        ('g','node','instance','g'),('i','node','instance','i'),
        ('foreign-owner','node','instance','b'),('foreign-generation','node','instance','d'),
        ('foreign-node','other','instance','a'),('foreign-instance','node','other','c');
        INSERT INTO lineage SELECT session_ref,CASE WHEN session_ref='foreign-owner' THEN 'other' ELSE 'owner' END FROM session_bindings;
        INSERT INTO humanstop_sessions SELECT session_ref,CASE WHEN session_ref='foreign-generation' THEN 'stale' ELSE 'g' END FROM session_bindings;
        PRAGMA query_only=ON;").unwrap();
    db
}

#[test]
fn exact_candidate_continuity_for_page_sizes_and_foreign_scope() {
    let db = fixture();
    let tx = db.unchecked_transaction().unwrap();
    let instance = instance();
    for size in [1, 2, 5, 8] {
        let mut after = String::new();
        let mut observed = Vec::new();
        loop {
            let (page, more) = read_candidates(&tx, "owner", &instance, "g", &after, size).unwrap();
            observed.extend(page.iter().map(|(_, native)| native.clone()));
            if !more {
                break;
            }
            after = page.last().unwrap().1.clone();
        }
        assert_eq!(observed, ["a", "c", "e", "g", "i"]);
    }
    assert!(matches!(
        read_candidates(&tx, "owner", &instance, "g", "", 0),
        Err(INVALID_CURSOR)
    ));
    assert!(matches!(
        read_candidates(&tx, "owner", &instance, "g", "", REGISTRY_LIMIT + 1),
        Err(INVALID_CURSOR)
    ));
}

#[test]
fn actual_pager_advances_empty_member_pages_and_refuses_missing_foreign_cursor() {
    let db = fixture();
    let tx = db.unchecked_transaction().unwrap();
    let instance = instance();
    let pager = MetadataPager::new(&tx, "owner", &instance, "g", "codex", &[]).unwrap();
    let other = MetadataPager::new(&tx, "owner", &instance, "g", "codex", &[]).unwrap();
    let first = pager.page(PageRequest::First, 2).unwrap();
    assert_eq!(first.examined, 2);
    assert!(first.members.is_empty());
    let cursor = first.next.unwrap();
    assert_eq!(cursor.after, "c");
    assert!(matches!(
        pager.page(PageRequest::Continue(None), 2),
        Err(INVALID_CURSOR)
    ));
    assert!(matches!(
        other.page(PageRequest::Continue(Some(&cursor)), 2),
        Err(INVALID_CURSOR)
    ));
    let second = pager.page(PageRequest::Continue(Some(&cursor)), 2).unwrap();
    assert_eq!(second.examined, 2);
    assert!(second.members.is_empty());
    let next = second.next.unwrap();
    assert_eq!(next.after, "g");
    let last = pager.page(PageRequest::Continue(Some(&next)), 2).unwrap();
    assert_eq!(last.examined, 1);
    assert!(last.members.is_empty() && last.next.is_none());
    let exact = pager.page(PageRequest::First, 5).unwrap();
    assert_eq!(exact.examined, 5);
    assert!(exact.next.is_none());
}

#[test]
fn exact_existing_key_range_and_duplicate_lookahead_refusal() {
    let db = fixture();
    let tx = db.unchecked_transaction().unwrap();
    let mut statement = tx
        .prepare(&format!("EXPLAIN QUERY PLAN {PAGE_SQL}"))
        .unwrap();
    let plan = statement
        .query_map(params!["owner", "node", "instance", "g", "c", 3], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join("\n");
    assert!(
        plan.contains("node_ref=? AND instance_id=? AND native_session_id>?"),
        "{plan}"
    );
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");

    // Deliberately malformed disposable schema, without the canonical unique
    // key. A duplicate in the extra lookahead must refuse, never skip it.
    let malformed = Connection::open_in_memory().unwrap();
    malformed.execute_batch("CREATE TABLE session_bindings(session_ref TEXT,node_ref TEXT,instance_id TEXT,native_session_id TEXT);
        CREATE TABLE lineage(session_ref TEXT,creator_ref TEXT);
        CREATE TABLE humanstop_sessions(session_ref TEXT,authority_generation TEXT);
        INSERT INTO session_bindings VALUES('a','node','instance','a'),('b','node','instance','a');
        INSERT INTO lineage VALUES('a','owner'),('b','owner');
        INSERT INTO humanstop_sessions VALUES('a','g'),('b','g');
        PRAGMA query_only=ON;").unwrap();
    let tx = malformed.unchecked_transaction().unwrap();
    let instance = instance();
    assert!(matches!(
        read_candidates(&tx, "owner", &instance, "g", "", 1),
        Err(INVALID_CURSOR)
    ));
}
