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
            observed.extend(page.iter().map(|(_, native, _)| native.clone()));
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

#[test]
fn actual_bounded_sweep_tracks_empty_pages_tail_and_lookahead_budget() {
    use super::super::metadata_sweep::{sweep, SweepBudget, SweepEnd};
    let db = fixture();
    let tx = db.unchecked_transaction().unwrap();
    let instance = instance();
    let pager = MetadataPager::new(&tx, "owner", &instance, "g", "codex", &[]).unwrap();
    let base = SweepBudget {
        page_size: 2,
        max_pages: 3,
        max_candidate_rows: 8,
    };
    let full = sweep(&pager, base);
    assert_eq!(full.end, SweepEnd::SnapshotTail);
    assert_eq!(
        (
            full.pages_attempted,
            full.candidate_rows,
            full.examined,
            full.members
        ),
        (3, 7, 5, 0)
    );

    let by_pages = sweep(
        &pager,
        SweepBudget {
            max_pages: 2,
            ..base
        },
    );
    assert_eq!(by_pages.end, SweepEnd::IncompletePageBudget);
    assert_eq!(
        (
            by_pages.pages_attempted,
            by_pages.candidate_rows,
            by_pages.examined,
            by_pages.members
        ),
        (2, 6, 4, 0)
    );

    let by_rows = sweep(
        &pager,
        SweepBudget {
            max_candidate_rows: 5,
            ..base
        },
    );
    assert_eq!(by_rows.end, SweepEnd::IncompleteCandidateBudget);
    assert_eq!(
        (
            by_rows.pages_attempted,
            by_rows.candidate_rows,
            by_rows.examined,
            by_rows.members
        ),
        (2, 5, 3, 0)
    );

    let exact = sweep(
        &pager,
        SweepBudget {
            page_size: 5,
            max_pages: 1,
            max_candidate_rows: 6,
        },
    );
    assert_eq!(exact.end, SweepEnd::SnapshotTail);
    assert_eq!(
        (
            exact.pages_attempted,
            exact.candidate_rows,
            exact.examined,
            exact.members
        ),
        (1, 5, 5, 0)
    );

    // Can't reserve a lookahead, so never issue a query or claim tail.
    let one = sweep(
        &pager,
        SweepBudget {
            max_candidate_rows: 1,
            ..base
        },
    );
    assert_eq!(one.end, SweepEnd::IncompleteCandidateBudget);
    assert_eq!(one.pages_attempted, 0);
    assert!(matches!(
        sweep(
            &pager,
            SweepBudget {
                max_pages: 5,
                ..base
            }
        )
        .end,
        SweepEnd::Unavailable(_)
    ));
}

#[test]
fn actual_lookahead_without_cursor_is_not_a_tail_or_count() {
    use super::super::metadata_sweep::{sweep, SweepBudget};
    let db = fixture();
    let tx = db.unchecked_transaction().unwrap();
    let instance = instance();
    let pager = MetadataPager::new(&tx, "owner", &instance, "g", "codex", &[]).unwrap();
    // Establish the lookahead using the real pager, then remove its cursor
    // in the disposable test only. The driver shares this page validation.
    let mut page = pager.page(PageRequest::First, 2).unwrap();
    assert!(page.has_more && page.next.is_some());
    page.next = None;
    let mut report = sweep(
        &pager,
        SweepBudget {
            page_size: 2,
            max_pages: 1,
            max_candidate_rows: 1,
        },
    );
    assert!(report.account_page(&page, 2, 3).is_err());
    assert!(matches!(
        report.end,
        super::super::metadata_sweep::SweepEnd::Unavailable(_)
    ));
    assert_eq!(
        (report.candidate_rows, report.examined, report.members),
        (0, 0, 0)
    );
}

#[test]
fn exhausted_walk_keeps_visited_rows_but_does_not_claim_tail() {
    use super::super::walk_registration_candidates;
    use std::cell::Cell;

    let db = fixture();
    let tx = db.unchecked_transaction().unwrap();
    let visited = Cell::new(0);
    let partial = walk_registration_candidates(
        &tx,
        "owner",
        &instance(),
        "g",
        || visited.get() == 2,
        |_, _, _| {
            visited.set(visited.get() + 1);
            Ok(())
        },
    )
    .unwrap();
    assert!(partial);
    assert_eq!(visited.get(), 2);
}
