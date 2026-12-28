use super::*;

#[test]
fn snippets_and_neighbors_are_bounded_and_keep_unicode_match() {
    let mut connection = test_connection();
    let long = format!("{} find_needle {}", "я".repeat(900), "я".repeat(900));
    upsert_messages(
        &mut connection,
        "session-a",
        &[message(1, &long), message(2, &long), message(3, &long)],
    )
    .unwrap();
    let hits = search(&connection, "session-a", "find_needle", 1, 3).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].snippet.contains("find"));
    assert!(hits[0].snippet.contains('‹'));
    assert!(hits[0].snippet.chars().count() <= SNIPPET_CHARS);
    assert!(
        hits[0]
            .context
            .iter()
            .all(|row| row.snippet.chars().count() <= SNIPPET_CHARS)
    );
    assert!(
        search(&connection, "session-a", "missing", 5, 0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn malformed_query_is_literal_and_sessions_stay_isolated() {
    let mut connection = test_connection();
    upsert_messages(&mut connection, "session-a", &[message(1, "safe marker")]).unwrap();
    upsert_messages(
        &mut connection,
        "session-b",
        &[message(1, "private secret")],
    )
    .unwrap();
    assert!(
        search(&connection, "session-a", "secret", 5, 0)
            .unwrap()
            .is_empty()
    );
    for query in ["\" OR secret", "* -", "NEAR(foo)", "{content}:secret"] {
        let result = search(&connection, "session-a", query, 5, 0);
        assert!(
            matches!(result, Ok(ref rows) if rows.is_empty())
                || matches!(result, Err(Error::InvalidQuery))
        );
    }
    assert!(matches!(
        search(&connection, "session-a", " ", 5, 0),
        Err(Error::InvalidQuery)
    ));
    assert!(matches!(
        search(&connection, "session-a", "safe", 0, 0),
        Err(Error::InvalidBounds)
    ));
    assert!(matches!(
        search(&connection, "session-a", "safe", 5, 4),
        Err(Error::InvalidBounds)
    ));
}

#[test]
fn duplicate_ids_or_numbers_are_rejected_atomically() {
    let mut connection = test_connection();
    let first = message(1, "first");
    let mut second = message(2, "second");
    second.message_no = 1;
    assert!(matches!(
        upsert_messages(
            &mut connection,
            "session-a",
            &[first.clone(), second.clone()]
        ),
        Err(Error::InvalidMessage)
    ));
    second.message_no = 2;
    second.message_id = first.message_id.clone();
    assert!(matches!(
        upsert_messages(&mut connection, "session-a", &[first, second]),
        Err(Error::InvalidMessage)
    ));
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM session_search_messages", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        0
    );
}
