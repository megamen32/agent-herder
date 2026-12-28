use super::*;

#[test]
fn stale_complete_observation_cannot_remove_a_newer_committed_tail() {
    let mut connection = test_connection();
    let first = vec![message(1, "first")];
    upsert_complete_messages(&mut connection, "session-a", &first).unwrap();
    let old_read = observation_revision(&connection, "session-a").unwrap();
    let new_read = old_read.clone();
    upsert_observation(
        &mut connection,
        "session-a",
        &[message(1, "first"), message(2, "new tail")],
        true,
        false,
        Some(&new_read),
    )
    .unwrap();
    let saved = observation_revision(&connection, "session-a").unwrap();
    assert!(matches!(
        upsert_observation(
            &mut connection,
            "session-a",
            &first,
            true,
            false,
            Some(&old_read)
        ),
        Err(Error::StaleObservation)
    ));
    assert_eq!(
        observation_revision(&connection, "session-a").unwrap(),
        saved
    );
    assert_eq!(
        last_assistant(&connection, "session-a")
            .unwrap()
            .unwrap()
            .message_no,
        2
    );
}

#[test]
fn invalid_observation_keeps_coverage_revision_and_rows_atomic() {
    let mut connection = test_connection();
    upsert_complete_messages(
        &mut connection,
        "session-a",
        &[message(1, "first"), message(2, "second")],
    )
    .unwrap();
    let saved = observation_revision(&connection, "session-a").unwrap();
    let mut collision = message(3, "rollbackmarker");
    collision.message_no = 2;
    for rows in [
        vec![message(3, "duplicate"), message(3, "duplicate")],
        vec![collision],
    ] {
        assert!(matches!(
            upsert_observation(&mut connection, "session-a", &rows, false, true, None),
            Err(Error::InvalidMessage)
        ));
        assert_eq!(
            observation_revision(&connection, "session-a").unwrap(),
            saved
        );
        let (count, partial): (i64, bool) = connection.query_row("SELECT (SELECT count(*) FROM session_search_messages WHERE session_ref='session-a'),content_truncated FROM session_search_state WHERE session_ref='session-a'", [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!((count, partial), (2, false));
        assert!(
            search(&connection, "session-a", "rollbackmarker", 5, 0)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn partial_normalized_rows_never_inherit_legacy_or_empty_completeness() {
    for empty_base in [false, true] {
        let mut connection = test_connection();
        if empty_base {
            upsert_complete_messages(&mut connection, "session-a", &[]).unwrap();
        } else {
            update_legacy_snapshot(
                &mut connection,
                "session-a",
                "legacy-full",
                "legacy text",
                false,
            )
            .unwrap();
        }
        upsert_messages(&mut connection, "session-a", &[message(1, "observed tail")]).unwrap();
        assert!(connection.query_row("SELECT content_truncated FROM session_search_state WHERE session_ref='session-a'", [], |row| row.get::<_, bool>(0)).unwrap());
    }
    let mut connection = test_connection();
    let rows = [message(1, "known full")];
    upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
    let saved = observation_revision(&connection, "session-a").unwrap();
    assert_eq!(
        upsert_messages(&mut connection, "session-a", &rows)
            .unwrap()
            .changed(),
        0
    );
    assert_eq!(
        observation_revision(&connection, "session-a").unwrap(),
        saved
    );
    let first_empty = upsert_complete_messages(&mut connection, "session-a", &[]).unwrap();
    assert_eq!(first_empty.deleted, 1);
    assert!(first_empty.changed() > 0);
    assert_eq!(
        upsert_complete_messages(&mut connection, "session-a", &[])
            .unwrap()
            .changed(),
        0
    );
}
