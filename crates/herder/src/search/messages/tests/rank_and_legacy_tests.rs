use super::*;

#[test]
fn migrated_snapshot_ids_remain_opaque_even_with_a_v5_complete_prefix() {
    use rusqlite::functions::FunctionFlags;
    use crate::search::index::IndexOutcome;
    let mut connection = Connection::open_in_memory().unwrap();
    connection.create_scalar_function(
        "herder_writer_version", 0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |_| Ok(4_i32),
    ).unwrap();
    connection.execute_batch("PRAGMA user_version=3;").unwrap();
    connection.execute_batch(include_str!("../../../store/migration_v3_v4.sql")).unwrap();
    let sources = [
        "messages:v2:complete:legacy",
        "opaque:v1:[\"source\",\"token\"]",
        "legacy\0with\"quote",
    ];
    for (number, source) in sources.iter().enumerate() {
        let session = format!("legacy-{number}");
        connection.execute(
            "INSERT INTO session_search_fts(session_ref,content) VALUES(?1,'oldraw')",
            [&session],
        ).unwrap();
        connection.execute(
            "INSERT INTO session_search_state VALUES(?1,?2,0)",
            params![session, source],
        ).unwrap();
    }
    let migration = connection.transaction().unwrap();
    migration.execute_batch(include_str!("../../../store/migration_v4_v5.sql")).unwrap();
    migration.commit().unwrap();
    connection.create_scalar_function(
        "herder_writer_version", 0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |_| Ok(5_i32),
    ).unwrap();
    for (number, source) in sources.iter().enumerate() {
        let session = format!("legacy-{number}");
        let saved = observation_revision(&connection, &session).unwrap();
        let revision = saved.snapshot_id.as_deref().unwrap();
        assert!(revision.starts_with(OPAQUE_REVISION), "v4 ID must be encoded as opaque");
        assert!(opaque_source_matches(revision, source), "source ID must round-trip");
        assert_eq!(update_legacy_snapshot_outcome(
            &mut connection, &session, source, "oldraw", false,
        ).unwrap(), IndexOutcome::Unchanged);
        assert_eq!(update_legacy_snapshot_outcome(
            &mut connection, &session, source, "newraw", false,
        ).unwrap(), IndexOutcome::Updated);
        assert_eq!(global_page(&connection, "oldraw", &[session.clone()], 0, 20, || {}).unwrap().1, 0);
        assert_eq!(global_page(&connection, "newraw", &[session], 0, 20, || {}).unwrap().1, 1);
    }
    upsert_complete_messages(&mut connection, "empty-v5", &[]).unwrap();
    let revision = observation_revision(&connection, "empty-v5").unwrap();
    assert_eq!(update_legacy_snapshot_outcome(
        &mut connection, "empty-v5", "messages:v2:complete:legacy", "stale", false,
    ).unwrap(), IndexOutcome::Skipped);
    assert_eq!(observation_revision(&connection, "empty-v5").unwrap(), revision);
}

#[test]
fn message_rank_counts_bytes_after_nul_and_keeps_plain_text_control() {
    let mut connection = test_connection();
    let texts = ["ab\0cd alpha tail", "ab cd alpha tail", "alpha tail", "я alpha"];
    let rows = texts.iter().enumerate()
        .map(|(index, text)| message(index as u64 + 1, text)).collect::<Vec<_>>();
    upsert_complete_messages(&mut connection, "own", &rows).unwrap();
    let hits = search(&connection, "own", "alpha", 20, 0).unwrap();
    assert_eq!(hits.len(), texts.len());
    for hit in &hits {
        assert_eq!(hit.score, texts[hit.message_no as usize - 1].len() as f64,
            "rank must include the complete UTF-8 message, including NUL");
    }
    assert_eq!(hits.iter().map(|hit| hit.message_no).collect::<Vec<_>>(), [4, 3, 1, 2]);
}

#[test]
fn message_rank_plan_intersects_before_scoring_and_never_highlights_candidates() {
    let sql = message_query_sql();
    for operation in ["highlight(", "snippet(", "bm25("] {
        assert!(!sql.contains(operation), "candidate ranking must not call {operation}");
    }
    assert!(sql.contains("count(DISTINCT term_id)=?3"));
    assert!(sql.find("AS score").unwrap() > sql.find("eligible AS").unwrap(),
        "score only complete term intersections");
    for tokenizer in [Tokenizer::Words, Tokenizer::Trigrams] {
        assert_eq!(message_rank_expression(tokenizer.table()),
            "1.0 * length(CAST(m.content AS BLOB))");
    }
}

#[test]
fn global_explicit_and_uses_the_same_unique_term_limit_as_plain_and() {
    for count in [31, 32, 33] {
        let terms = (0..count).map(|number| format!("term{number}")).collect::<Vec<_>>();
        for separator in [" ", " AND "] {
            let result = global_plan(&terms.join(separator));
            if count <= 32 {
                assert_eq!(result.unwrap().terms.len(), count);
            } else {
                assert!(matches!(result,
                    Err(rusqlite::Error::InvalidParameterName(code)) if code == QUERY_LIMIT_CODE),
                    "both AND spellings must reject 33 unique terms");
            }
        }
    }
    for separator in [" ", " AND ", " OR "] {
        assert_eq!(global_plan(&vec!["same"; 33].join(separator)).unwrap().terms.len(), 1);
    }
}

#[test]
fn legacy_snapshot_updates_cannot_overwrite_normalized_corpus() {
    let mut connection = test_connection();
    assert!(
        update_legacy_snapshot(&mut connection, "session-a", "old", "oldraw", false).unwrap()
    );
    upsert_messages(
        &mut connection,
        "session-a",
        &[message(1, "new normalized")],
    )
    .unwrap();
    let revision = observation_revision(&connection, "session-a").unwrap();
    assert_eq!(
        update_legacy_snapshot_outcome(&mut connection, "session-a", "next", "newraw", false)
            .unwrap(),
        crate::search::index::IndexOutcome::Skipped
    );
    assert_eq!(
        observation_revision(&connection, "session-a").unwrap(),
        revision
    );
    assert!(
        !update_legacy_snapshot(&mut connection, "session-a", "next", "newraw", false).unwrap()
    );
    assert_eq!(
        search(&connection, "session-a", "normalized", 5, 0)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        global_page(&connection, "oldraw", &["session-a".into()], 0, 5, || {})
            .unwrap()
            .1,
        1
    );
    upsert_complete_messages(
        &mut connection,
        "session-a",
        &[message(1, "new normalized")],
    )
    .unwrap();
    assert_eq!(
        global_page(&connection, "oldraw", &["session-a".into()], 0, 5, || {})
            .unwrap()
            .1,
        0
    );
}
#[test]
fn complete_empty_observation_clears_index_but_partial_empty_does_nothing() {
    let mut connection = test_connection();
    let initial_changes = connection.total_changes();
    assert_eq!(
        upsert_messages(&mut connection, "session-a", &[]).unwrap(),
        IndexUpdate::default()
    );
    assert_eq!(connection.total_changes(), initial_changes);
    upsert_messages(&mut connection, "session-a", &[message(1, "old content")]).unwrap();
    upsert_complete_messages(&mut connection, "session-a", &[]).unwrap();
    assert!(matches!(
        search(&connection, "session-a", "old", 5, 0),
        Err(Error::IndexEmpty)
    ));
    assert_eq!(last_assistant(&connection, "session-a").unwrap(), None);
    let truncated: bool = connection
        .query_row(
            "SELECT content_truncated FROM session_search_state WHERE session_ref='session-a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!truncated);
    let changes = connection.total_changes();
    upsert_complete_messages(&mut connection, "session-a", &[]).unwrap();
    assert_eq!(connection.total_changes(), changes);
}
#[test]
fn dated_excerpt_filters_native_message_time_before_ranking() {
    let mut connection = test_connection();
    let mut rows = vec![
        message(1, "needle before window"),
        message(2, "needle in window"),
        message(3, "needle at upper boundary"),
        message(4, "needle tool"),
        message(5, "needle unknown time"),
    ];
    rows[0].timestamp_ms = Some(999);
    rows[1].timestamp_ms = Some(1000);
    rows[2].timestamp_ms = Some(2000);
    rows[3].timestamp_ms = Some(1500);
    rows[3].role = "tool".into();
    upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
    let excerpt = dated_excerpt(&connection, "session-a", "needle", Some(1000), Some(2000))
        .unwrap()
        .unwrap();
    assert!(excerpt.contains("in window"));
    assert!(!excerpt.contains("upper boundary"));
    assert!(
        dated_excerpt(&connection, "session-a", "needle", Some(2001), Some(3000))
            .unwrap()
            .is_none()
    );
    let words = fts_data(&connection, "session_search_fts");
    rows[1].timestamp_ms = Some(2500);
    upsert_messages(&mut connection, "session-a", &rows[1..2]).unwrap();
    assert_eq!(fts_data(&connection, "session_search_fts"), words);
    assert!(
        dated_excerpt(&connection, "session-a", "needle", Some(1000), Some(2000))
            .unwrap()
            .is_none()
    );
}
