use super::*;

#[test]
fn unchanged_and_metadata_only_updates_do_not_rewrite_fts() {
    let mut connection = test_connection();
    let mut rows = corpus();
    upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
    let changes = connection.total_changes();
    let words = fts_data(&connection, "session_search_fts");
    let trigrams = fts_data(&connection, "session_search_trigrams");
    let stats = upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
    assert_eq!(
        stats,
        IndexUpdate {
            inserted: 0,
            updated: 0,
            unchanged: 200,
            ..IndexUpdate::default()
        }
    );
    assert_eq!(connection.total_changes(), changes);
    rows[198].finished_at = None;
    let stats = upsert_messages(&mut connection, "session-a", &rows[198..199]).unwrap();
    assert_eq!(stats.updated, 1);
    assert_eq!(fts_data(&connection, "session_search_fts"), words);
    assert_eq!(fts_data(&connection, "session_search_trigrams"), trigrams);
    rows[198].text = "brandnewneedle".into();
    upsert_messages(&mut connection, "session-a", &rows[198..199]).unwrap();
    assert_eq!(
        search(&connection, "session-a", "brandnewneedle", 5, 0).unwrap()[0].message_no,
        199
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM session_search_messages WHERE session_ref='session-a'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        200
    );
}

#[test]
fn full_snapshot_can_renumber_without_fts_rewrites_and_remove_deleted_rows() {
    let mut connection = test_connection();
    let mut rows = vec![message(1, "first"), message(2, "second")];
    upsert_messages(&mut connection, "session-a", &rows).unwrap();
    let words = fts_data(&connection, "session_search_fts");
    rows[0].message_no = 2;
    rows[1].message_no = 1;
    upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
    assert_eq!(fts_data(&connection, "session_search_fts"), words);
    assert_eq!(
        last_assistant(&connection, "session-a")
            .unwrap()
            .unwrap()
            .text,
        "first"
    );
    upsert_complete_messages(&mut connection, "session-a", &rows[0..1]).unwrap();
    assert!(
        search(&connection, "session-a", "second", 5, 0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn legacy_snapshot_is_never_returned_as_a_message() {
    let mut connection = test_connection();
    connection.execute("INSERT INTO session_search_messages(session_ref,message_id,message_no,role,content,is_final) VALUES('session-a','@legacy',0,'legacy','private legacy marker',0)", []).unwrap();
    assert!(matches!(
        search(&connection, "session-a", "legacy", 5, 0),
        Err(Error::IndexEmpty)
    ));
    upsert_messages(
        &mut connection,
        "session-a",
        &[message(1, "normal message")],
    )
    .unwrap();
    assert!(
        search(&connection, "session-a", "legacy", 5, 0)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM session_search_messages WHERE message_no=0",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    upsert_complete_messages(
        &mut connection,
        "session-a",
        &[message(1, "normal message")],
    )
    .unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM session_search_messages WHERE message_no=0",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}
