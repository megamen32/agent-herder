use super::*;

#[test]
fn global_search_counts_sessions_and_plain_and_can_cross_messages() {
    let mut connection = test_connection();
    upsert_complete_messages(
        &mut connection,
        "session-a",
        &[
            message(1, "alpha first"),
            message(2, "beta second"),
            message(3, "alpha repeated"),
        ],
    )
    .unwrap();
    upsert_complete_messages(&mut connection, "session-b", &[message(1, "alpha only")])
        .unwrap();
    upsert_complete_messages(
        &mut connection,
        "hidden",
        &[message(1, "alpha beta private")],
    )
    .unwrap();
    let allowed = vec!["session-a".into(), "session-b".into()];
    let (hits, total) = global_page(&connection, "alpha beta", &allowed, 0, 5, || {}).unwrap();
    assert_eq!(total, 1);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0, "session-a");
    assert!(hits[0].1.contains('‹'));
    assert_eq!(
        global_page(&connection, "alpha", &allowed, 0, 1, || {})
            .unwrap()
            .1,
        2
    );
    assert_eq!(
        global_page(&connection, "alpha OR beta", &allowed, 0, 5, || {})
            .unwrap()
            .1,
        2
    );
    assert_eq!(
        global_page(&connection, "\"alpha beta\"", &allowed, 0, 5, || {})
            .unwrap()
            .1,
        0
    );
    let (hits, total) =
        global_page(&connection, "alpha AND beta", &allowed, 0, 5, || {}).unwrap();
    assert_eq!(total, 1);
    assert_eq!(hits[0].0, "session-a");
    let (hits, total) =
        global_page(&connection, "alpha NOT beta", &allowed, 0, 5, || {}).unwrap();
    assert_eq!(total, 1);
    assert_eq!(hits[0].0, "session-b");
    let (hits, total) = global_page(
        &connection,
        "(alpha OR gamma) AND beta",
        &allowed,
        0,
        5,
        || {},
    )
    .unwrap();
    assert_eq!(total, 1);
    assert_eq!(hits[0].0, "session-a");
}

#[test]
fn global_boolean_sets_match_document_reference_and_keep_positive_snippets() {
    let mut connection = test_connection();
    connection.execute_batch("CREATE VIRTUAL TABLE expected_global USING fts5(session_ref UNINDEXED, content, tokenize='unicode61 remove_diacritics 2')").unwrap();
    let corpus: &[(&str, &[&str])] = &[
        (
            "session-a",
            &["alpha first", "beta second", "error occurred", "rollback"],
        ),
        ("session-b", &["alpha only"]),
        ("session-c", &["gamma first", "beta second"]),
        ("session-d", &["alpha", "gamma", "delta"]),
        ("session-e", &["error occurred rollback"]),
        ("session-f", &["alpha", "beta", "gamma"]),
        ("hidden", &["alpha beta gamma delta"]),
    ];
    for (session, texts) in corpus {
        let rows = texts
            .iter()
            .enumerate()
            .map(|(index, text)| message(index as u64 + 1, text))
            .collect::<Vec<_>>();
        upsert_complete_messages(&mut connection, session, &rows).unwrap();
        connection
            .execute(
                "INSERT INTO expected_global(session_ref,content) VALUES(?1,?2)",
                params![session, texts.join("\n")],
            )
            .unwrap();
    }
    let allowed = corpus
        .iter()
        .filter(|(session, _)| *session != "hidden")
        .map(|(session, _)| (*session).to_owned())
        .collect::<Vec<_>>();
    let encoded = serde_json::to_string(&allowed).unwrap();
    for query in [
        "alpha AND beta",
        "alpha NOT beta",
        "(alpha OR gamma) AND beta",
        "alpha OR gamma AND beta",
        "alpha NOT beta gamma",
        "alpha AND beta NOT gamma",
        "(alpha OR gamma) NOT (beta OR delta)",
        "alpha NOT (beta NOT gamma)",
        "alpha NOT beta NOT gamma",
        "\"error occurred\" rollback",
        "\"error\" + \"occurred\" AND rollback",
        "content:(alpha AND beta)",
        "{content}:(alpha OR gamma) NOT -session_ref:beta",
        "alp* AND beta",
        "\"AND\" OR gamma",
        "(alpha AND beta) OR (gamma NOT delta)",
    ] {
        let mut statement = connection.prepare(
            "SELECT session_ref FROM expected_global WHERE expected_global MATCH ?1 AND session_ref IN (SELECT value FROM json_each(?2))",
        ).unwrap();
        let expected = statement
            .query_map(params![query, encoded], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<BTreeSet<_>>>()
            .unwrap();
        let (hits, total) = global_page(&connection, query, &allowed, 0, 20, || {}).unwrap();
        assert_eq!(total, expected.len(), "query {query}");
        assert_eq!(
            hits.into_iter()
                .map(|(session, _)| session)
                .collect::<BTreeSet<_>>(),
            expected,
            "query {query}"
        );
    }
    let (hits, _) = global_page(
        &connection,
        "(alpha NOT beta) OR gamma",
        &allowed,
        0,
        20,
        || {},
    )
    .unwrap();
    let snippet = &hits
        .iter()
        .find(|(session, _)| session == "session-f")
        .unwrap()
        .1;
    assert!(snippet.contains("‹gamma›"), "{snippet}");
    assert!(
        !snippet.contains("alpha") && !snippet.contains("beta"),
        "{snippet}"
    );
    let (first, total) =
        global_page(&connection, "alpha AND beta", &allowed, 0, 1, || {}).unwrap();
    let (second, next_total) =
        global_page(&connection, "alpha AND beta", &allowed, 1, 1, || {}).unwrap();
    assert_eq!((total, next_total), (2, 2));
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert_ne!(first[0].0, second[0].0);
}

#[test]
fn global_phrase_and_near_remain_message_local_and_parser_is_bounded() {
    let mut connection = test_connection();
    upsert_complete_messages(
        &mut connection,
        "split",
        &[message(1, "alpha"), message(2, "beta")],
    )
    .unwrap();
    upsert_complete_messages(&mut connection, "together", &[message(1, "alpha beta")]).unwrap();
    let allowed = vec!["split".into(), "together".into()];
    for query in ["\"alpha beta\"", "NEAR(alpha beta, 2)", "alpha + beta"] {
        let (hits, total) = global_page(&connection, query, &allowed, 0, 5, || {}).unwrap();
        assert_eq!(total, 1, "query {query}");
        assert_eq!(hits[0].0, "together", "query {query}");
    }
    for query in ["alpha AND".to_owned(), "a OR ".repeat(128)] {
        assert!(
            matches!(
                global_page(&connection, &query, &allowed, 0, 5, || {}),
                Err(rusqlite::Error::InvalidQuery)
            ),
            "{query}"
        );
    }
    let nested = format!("{}alpha{}", "(".repeat(65), ")".repeat(65));
    assert!(
        matches!(
            global_page(&connection, &nested, &allowed, 0, 5, || {}),
            Err(rusqlite::Error::InvalidParameterName(code)) if code == QUERY_LIMIT_CODE
        ),
        "nesting must retain the distinct resource-limit error"
    );
}
