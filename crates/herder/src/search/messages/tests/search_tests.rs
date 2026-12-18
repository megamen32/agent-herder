use super::*;

#[test]
fn finds_russian_english_and_identifier_in_200_messages() {
    let mut connection = test_connection();
    let stats = upsert_complete_messages(&mut connection, "session-a", &corpus()).unwrap();
    assert_eq!(stats.inserted, 200);
    for (query, expected) in [
        ("восстановление", 37),
        ("durable persistence", 112),
        ("cafe", 112),
        ("load_session_cache_entry", 173),
        ("ssion_ca", 173),
    ] {
        let hits = search(&connection, "session-a", query, 5, 1).unwrap();
        assert_eq!(hits.len(), 1, "query {query}");
        assert_eq!(hits[0].message_no, expected, "query {query}");
        assert!(hits[0].snippet.contains('‹'));
        assert!(hits[0].snippet.chars().count() <= SNIPPET_CHARS);
        assert!(hits[0].score.is_finite());
        assert_eq!(hits[0].context.len(), 2);
    }
}

#[test]
fn message_terms_combine_word_and_substring_hits_before_limiting() {
    let mut connection = test_connection();
    let mut rows = (1..=40)
        .map(|number| message(number, "go go go go go"))
        .collect::<Vec<_>>();
    rows.push(message(41, "go xx_cache_suffix"));
    rows.push(message(42, "xx_cache_suffix only"));
    upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
    for limit in [1, 5, 20] {
        let hits = search(&connection, "session-a", "go che_suf", limit, 0).unwrap();
        assert_eq!(
            hits.iter().map(|hit| hit.message_no).collect::<Vec<_>>(),
            [41]
        );
    }
    upsert_complete_messages(
        &mut connection,
        "split",
        &[message(1, "go"), message(2, "xx_cache_suffix")],
    )
    .unwrap();
    assert!(
        search(&connection, "split", "go che_suf", 5, 0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn repeated_boolean_terms_do_not_multiply_scored_evidence() {
    let mut connection = test_connection();
    upsert_complete_messages(&mut connection, "session-a", &[message(1, "alpha beta")])
        .unwrap();
    let count = |query: &str| {
        let plan = global_plan(query).unwrap();
        let encoded = serde_json::to_string(&plan.terms).unwrap();
        connection
            .query_row(
                &format!(
                    "{} SELECT count(*) FROM candidates",
                    global_ctes(&plan, true)
                ),
                params![encoded, "[\"session-a\"]"],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    let single = count("alpha");
    assert!(single > 0);
    for repeats in [2, 4, 40] {
        assert_eq!(count(&vec!["alpha"; repeats].join(" OR ")), single);
    }
    assert!(
        count("alpha OR beta") > single,
        "distinct positive terms keep evidence"
    );
    assert_eq!(
        count("alpha NOT beta"),
        0,
        "negative branches cannot supply evidence"
    );
}

#[test]
fn normalized_dated_excerpt_scrubs_before_highlighting_and_cropping() {
    let mut connection = test_connection();
    let synthetic = "fixture_secret_value";
    let text = format!(
        "{} password={synthetic} needle retained",
        "prefix ".repeat(100)
    );
    let mut item = message(1, &text);
    item.timestamp_ms = Some(1500);
    upsert_complete_messages(&mut connection, "session-a", &[item]).unwrap();
    let excerpt = dated_excerpt(&connection, "session-a", "needle", Some(1000), Some(2000))
        .unwrap()
        .unwrap();
    assert!(excerpt.contains("‹needle›"), "{excerpt}");
    assert!(excerpt.contains("[redacted]"), "{excerpt}");
    assert!(!excerpt.contains(synthetic));
    assert!(excerpt.chars().count() <= SNIPPET_CHARS);
    let secret_match =
        dated_excerpt(&connection, "session-a", synthetic, Some(1000), Some(2000))
            .unwrap()
            .unwrap();
    assert!(!secret_match.contains(synthetic));
    assert_eq!(
        scrubbed_dated_excerpt("İstanbul NEEDLE", "needle"),
        "İstanbul ‹NEEDLE›"
    );
}

#[test]
fn final_answer_skips_intermediate_tool_and_empty_messages() {
    let mut connection = test_connection();
    let mut rows = vec![
        message(1, "Finished first answer"),
        message(2, "Still thinking"),
        message(3, "Tool output"),
        message(4, "   "),
        message(5, "Final without source timestamp"),
        message(6, "More commentary"),
    ];
    rows[1].is_final = false;
    rows[2].role = "tool".into();
    rows[4].finished_at = None;
    rows[5].is_final = false;
    upsert_messages(&mut connection, "session-a", &rows).unwrap();
    assert_eq!(
        last_assistant(&connection, "session-a").unwrap(),
        Some(LastAssistant {
            message_no: 5,
            text: "Final without source timestamp".into(),
            finished_at: None
        })
    );
    assert_eq!(last_assistant(&connection, "missing").unwrap(), None);
    let plan: Vec<String> = connection.prepare("EXPLAIN QUERY PLAN SELECT message_no,content,finished_at FROM session_search_messages WHERE session_ref=?1 AND message_no>0 AND role='assistant' AND is_final=1 AND length(trim(content))>0 ORDER BY message_no DESC LIMIT 1").unwrap()
        .query_map(["session-a"], |row| row.get(3)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    assert!(
        plan.iter()
            .any(|line| line.contains("session_search_last_assistant"))
    );
}
