use super::test_support::{address, connection, indexed_content, saved_snapshot, session_ref};
use super::{IndexOutcome, update_session};
use rusqlite::Connection;
use std::num::NonZeroUsize;

#[test]
fn coverage_source_selection_is_pure() {
    for (version, expected) in [(0, super::CoverageSource::LegacyFts), (4, super::CoverageSource::LegacyFts), (5, super::CoverageSource::MessageRows)] {
        assert_eq!(super::coverage_source(version), expected);
    }
}

#[test]
fn v5_coverage_selects_indexed_message_rows() {
    let connection = crate::search::messages::test_connection();
    let coverage = super::coverage_sql(super::coverage_source(5));
    let mut statement = connection.prepare(&format!("EXPLAIN QUERY PLAN {coverage}")).unwrap();
    let plan = statement.query_map(rusqlite::params!["[\"session-a\"]", 5, crate::search::messages::COMPLETE_REVISION], |row| row.get::<_, String>(3)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap().join("\n");
    assert!(
        plan.lines().any(|step| step.starts_with("SEARCH m USING ")
            && step.contains("INDEX session_search_message_order ")
            && step.contains("(session_ref=?)")),
        "coverage must search message rows by indexed session: {plan}"
    );
    // json_each is also a virtual table; reject the actual FTS source.
    assert!(!coverage.contains("session_search_fts"), "coverage must not read FTS: {coverage}");
}

#[test]
fn complete_empty_v5_is_distinct_from_never_observed_coverage() {
    let mut connection = crate::search::messages::test_connection();
    let allowed = vec!["session-a".to_owned()];
    assert!(super::has_truncated_allowed_session(&connection, &allowed).unwrap());
    crate::search::messages::upsert_complete_messages(&mut connection, "session-a", &[])
        .unwrap();
    assert!(!super::has_truncated_allowed_session(&connection, &allowed).unwrap());
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM session_search_fts", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(
        super::has_truncated_allowed_session(&connection, &["never-observed".into()]).unwrap()
    );
    connection.execute("INSERT INTO session_search_state(session_ref,snapshot_id,content_truncated) VALUES('old-v5','messages:opaque-existing-revision',0)", []).unwrap();
    assert!(super::has_truncated_allowed_session(&connection, &["old-v5".into()]).unwrap());
}

#[test]
fn page_coverage_count_and_hits_share_one_snapshot() {
    use std::sync::mpsc;
    let path = std::env::temp_dir().join(format!(
        "herder-search-snapshot-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut reader = Connection::open(&path).unwrap();
    reader.pragma_update(None, "journal_mode", "WAL").unwrap();
    reader.execute_batch("CREATE VIRTUAL TABLE session_search_fts USING fts5(session_ref UNINDEXED, content, tokenize='unicode61'); CREATE TABLE session_search_state(session_ref TEXT PRIMARY KEY NOT NULL, snapshot_id TEXT NOT NULL, content_truncated INTEGER NOT NULL CHECK(content_truncated IN (0,1))) STRICT;").unwrap();
    let a = address("node", "profile", "a");
    let b = address("node", "profile", "b");
    update_session(&mut reader, &a, "1", "other", false).unwrap();
    update_session(&mut reader, &b, "1", "hello", false).unwrap();
    let (ready_tx, ready_rx) = mpsc::sync_channel(0);
    let (done_tx, done_rx) = mpsc::sync_channel(0);
    let writer_path = path.clone();
    let writer_a = a.clone();
    let writer = std::thread::spawn(move || {
        let mut connection = Connection::open(writer_path).unwrap();
        ready_rx.recv().unwrap();
        update_session(&mut connection, &writer_a, "2", "hello", true).unwrap();
        done_tx.send(()).unwrap();
    });
    let page = super::search_page_with_hook(
        &reader,
        "hello",
        &[a, b.clone()],
        true,
        0,
        NonZeroUsize::new(1).unwrap(),
        || {
            ready_tx.send(()).unwrap();
            done_rx
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap();
        },
    )
    .unwrap();
    writer.join().unwrap();
    assert_eq!(page.coverage, super::SearchCoverage::Complete);
    assert_eq!(page.total_hits, 1);
    assert_eq!(page.hits[0].session, b);
    assert_eq!(page.next_offset, None);
    drop(reader);
    let _ = std::fs::remove_file(path);
}

#[test]
fn search_preserves_caller_owned_transaction() {
    let mut connection = connection();
    let a = address("node", "profile", "a");
    update_session(&mut connection, &a, "1", "hello", false).unwrap();
    connection.execute_batch("BEGIN DEFERRED").unwrap();
    let page = super::search_page(
        &connection,
        "hello",
        &[a],
        true,
        0,
        NonZeroUsize::new(1).unwrap(),
    )
    .unwrap();
    assert_eq!(page.total_hits, 1);
    assert!(!connection.is_autocommit());
    connection.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn missing_authorized_session_cannot_claim_complete_coverage() {
    let mut connection = connection();
    let missing = address("node", "profile", "not-indexed");
    let page = super::search_page(
        &connection,
        "hello",
        &[missing],
        true,
        0,
        NonZeroUsize::new(10).unwrap(),
    )
    .unwrap();
    assert_eq!(page.coverage, super::SearchCoverage::Partial);
    let indexed = address("node", "profile", "lost-document");
    update_session(&mut connection, &indexed, "v1", "hello", false).unwrap();
    connection
        .execute(
            "DELETE FROM session_search_fts WHERE session_ref=?1",
            [session_ref(&indexed)],
        )
        .unwrap();
    let page = super::search_page(
        &connection,
        "hello",
        &[indexed.clone()],
        true,
        0,
        NonZeroUsize::new(10).unwrap(),
    )
    .unwrap();
    assert_eq!(page.coverage, super::SearchCoverage::Partial);
    assert_eq!(
        update_session(&mut connection, &indexed, "v1", "hello", false).unwrap(),
        IndexOutcome::Updated
    );
    let page = super::search_page(
        &connection,
        "hello",
        &[indexed],
        true,
        0,
        NonZeroUsize::new(10).unwrap(),
    )
    .unwrap();
    assert_eq!(page.coverage, super::SearchCoverage::Complete);
}

#[test]
fn changed_snapshot_replaces_only_its_canonical_session() {
    let mut connection = connection();
    let first = address("node-a", "instance-1", "same-native-id");
    let second = address("node-b", "instance-1", "same-native-id");
    assert_eq!(
        update_session(&mut connection, &first, "snapshot-1", "alpha old", false).unwrap(),
        IndexOutcome::Updated
    );
    update_session(
        &mut connection,
        &second,
        "snapshot-a",
        "bravo retained",
        false,
    )
    .unwrap();

    assert_eq!(
        update_session(
            &mut connection,
            &first,
            "snapshot-2",
            "alpha refreshed",
            false
        )
        .unwrap(),
        IndexOutcome::Updated
    );

    assert_eq!(
        indexed_content(&connection, &first).as_deref(),
        Some("alpha refreshed")
    );
    assert_eq!(
        saved_snapshot(&connection, &first).as_deref(),
        Some("snapshot-2")
    );
    assert_eq!(
        indexed_content(&connection, &second).as_deref(),
        Some("bravo retained")
    );
    assert_eq!(
        saved_snapshot(&connection, &second).as_deref(),
        Some("snapshot-a")
    );
    let old_match: i64 = connection
        .query_row(
            "SELECT count(*) FROM session_search_fts WHERE session_search_fts MATCH 'old'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(old_match, 0);
}

#[test]
fn equal_snapshot_id_skips_reindex_even_if_caller_content_differs() {
    let mut connection = connection();
    let session = address("node-a", "profile-1", "native-1");
    update_session(
        &mut connection,
        &session,
        "snapshot-v1",
        "initial words",
        false,
    )
    .unwrap();

    assert_eq!(
        update_session(
            &mut connection,
            &session,
            "snapshot-v1",
            "different words",
            false
        )
        .unwrap(),
        IndexOutcome::Unchanged
    );
    assert_eq!(
        indexed_content(&connection, &session).as_deref(),
        Some("initial words")
    );
    assert_eq!(
        saved_snapshot(&connection, &session).as_deref(),
        Some("snapshot-v1")
    );
}

#[test]
fn failed_snapshot_write_rolls_back_the_fts_replacement() {
    let mut connection = connection();
    let session = address("node-a", "profile-1", "native-1");
    update_session(
        &mut connection,
        &session,
        "snapshot-1",
        "before update",
        false,
    )
    .unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_search_snapshot BEFORE UPDATE ON session_search_state \
             BEGIN SELECT RAISE(ABORT, 'snapshot write rejected'); END;",
        )
        .unwrap();

    assert!(
        update_session(
            &mut connection,
            &session,
            "snapshot-2",
            "after update",
            false
        )
        .is_err()
    );
    assert_eq!(
        indexed_content(&connection, &session).as_deref(),
        Some("before update")
    );
    assert_eq!(
        saved_snapshot(&connection, &session).as_deref(),
        Some("snapshot-1")
    );
}

#[test]
fn rejects_incomplete_identity_or_empty_snapshot_before_writing() {
    let mut connection = connection();
    let mut incomplete = address("node-a", "profile-1", "native-1");
    incomplete.instance.instance_id.clear();
    assert!(
        update_session(&mut connection, &incomplete, "snapshot-v1", "text", false).is_err()
    );

    let session = address("node-a", "profile-2", "native-2");
    assert!(update_session(&mut connection, &session, "", "text", false).is_err());
    assert_eq!(indexed_content(&connection, &session), None);
    assert_eq!(saved_snapshot(&connection, &session), None);
}

#[test]
fn search_applies_acl_before_count_limit_and_offset() {
    let mut connection = connection();
    let allowed_a = address("node-a", "instance-1", "session-a");
    let allowed_b = address("node-b", "instance-1", "session-b");
    let hidden = address("node-0-secret", "instance-secret", "hidden-session");
    update_session(&mut connection, &allowed_a, "snap-a", "needle alpha", false).unwrap();
    update_session(&mut connection, &allowed_b, "snap-b", "needle bravo", false).unwrap();
    update_session(
        &mut connection,
        &hidden,
        "snap-hidden",
        "needle needle needle needle needle private",
        false,
    )
    .unwrap();

    let first = super::search_page(
        &connection,
        "needle",
        &[allowed_a.clone(), allowed_b.clone()],
        true,
        0,
        NonZeroUsize::new(1).unwrap(),
    )
    .unwrap();
    assert_eq!(first.total_hits, 2);
    assert_eq!(first.hits.len(), 1);
    assert_eq!(first.next_offset, Some(1));
    assert!([&allowed_a, &allowed_b].contains(&&first.hits[0].session));
    assert_eq!(first.coverage, super::SearchCoverage::Complete);

    let second = super::search_page(
        &connection,
        "needle",
        &[allowed_a.clone(), allowed_b.clone()],
        true,
        1,
        NonZeroUsize::new(1).unwrap(),
    )
    .unwrap();
    assert_eq!(second.total_hits, 2);
    assert_eq!(second.hits.len(), 1);
    assert_eq!(second.next_offset, None);
    assert!([&allowed_a, &allowed_b].contains(&&second.hits[0].session));
    assert_ne!(first.hits[0].session, second.hits[0].session);
}

#[test]
fn coverage_is_partial_for_incomplete_sources_or_truncated_allowed_transcripts() {
    let mut connection = connection();
    let truncated = address("node-a", "instance-1", "truncated-session");
    let complete = address("node-b", "instance-1", "complete-session");
    update_session(
        &mut connection,
        &truncated,
        "snap-truncated",
        "unrelated transcript",
        true,
    )
    .unwrap();
    update_session(
        &mut connection,
        &complete,
        "snap-complete",
        "needle complete",
        false,
    )
    .unwrap();

    let transcript_partial = super::search_page(
        &connection,
        "needle",
        &[truncated.clone(), complete.clone()],
        true,
        0,
        NonZeroUsize::new(5).unwrap(),
    )
    .unwrap();
    assert_eq!(transcript_partial.total_hits, 1);
    assert_eq!(transcript_partial.coverage, super::SearchCoverage::Partial);

    let source_partial = super::search_page(
        &connection,
        "needle",
        &[complete],
        false,
        0,
        NonZeroUsize::new(5).unwrap(),
    )
    .unwrap();
    assert_eq!(source_partial.total_hits, 1);
    assert_eq!(source_partial.coverage, super::SearchCoverage::Partial);
}

#[test]
fn empty_acl_allowlist_returns_no_hits_or_count() {
    let mut connection = connection();
    let hidden = address("node-secret", "instance-secret", "hidden-session");
    update_session(
        &mut connection,
        &hidden,
        "snap-hidden",
        "needle private",
        false,
    )
    .unwrap();

    let page = super::search_page(
        &connection,
        "needle",
        &[],
        true,
        0,
        NonZeroUsize::new(10).unwrap(),
    )
    .unwrap();
    assert!(page.hits.is_empty());
    assert_eq!(page.total_hits, 0);
    assert_eq!(page.next_offset, None);
    assert_eq!(page.coverage, super::SearchCoverage::Complete);
}
#[test]
fn v5_global_search_shares_message_rows_and_retains_acl_pagination() {
    let mut connection = crate::search::messages::test_connection();
    let own = address("node", "instance", "own");
    let hidden = address("node", "instance", "hidden");
    let message = |number, text: &str| crate::search::messages::IndexedMessage {
        message_id: format!("id-{number}"),
        message_no: number,
        role: "assistant".into(),
        text: text.into(),
        finished_at: None,
        timestamp_ms: None,
        is_final: true,
    };
    for session in [&own, &hidden] {
        crate::search::messages::upsert_complete_messages(
            &mut connection,
            &super::canonical_session_ref(session).unwrap(),
            &[message(1, "alpha first"), message(2, "beta second")],
        )
        .unwrap();
    }
    let page = super::search_page(
        &connection,
        "alpha beta",
        &[own.clone()],
        true,
        0,
        NonZeroUsize::new(1).unwrap(),
    )
    .unwrap();
    assert_eq!(page.total_hits, 1);
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].session, own);
    assert_eq!(page.next_offset, None);
    assert_eq!(page.coverage, super::SearchCoverage::Complete);
    let snapshot_before = saved_snapshot(&connection, &own);
    assert_eq!(
        super::update_session(
            &mut connection,
            &own,
            "raw",
            "obsolete whole transcript",
            false,
        )
        .unwrap(),
        IndexOutcome::Skipped
    );
    assert_eq!(saved_snapshot(&connection, &own), snapshot_before);
    let retained_page = super::search_page(
        &connection,
        "alpha beta",
        &[own.clone()],
        true,
        0,
        NonZeroUsize::new(1).unwrap(),
    )
    .unwrap();
    assert_eq!(retained_page, page);
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM session_search_messages", [], |row| {
                row.get::<_, i64>(0)
            },)
            .unwrap(),
        4
    );
}
