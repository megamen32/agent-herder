//! Existing-API behavioural regressions for the confirmed PR275 review findings.
//! This file must compile before any implementation patch is applied.
use crate::search::{
    messages::{IndexedMessage, dated_excerpt, search, test_connection, upsert_complete_messages},
    observation::message_observations,
};
use serde_json::json;

fn fixture_message(number: u64, text: &str) -> IndexedMessage {
    IndexedMessage {
        message_id: format!("review-fixture-{number}"),
        message_no: number,
        role: "user".into(),
        text: text.into(),
        finished_at: None,
        timestamp_ms: Some(1500),
        is_final: false,
    }
}

#[test]
fn review_regression_completed_chatgpt_without_channel_is_final() {
    let rows = message_observations(&[json!({
        "id":"answer", "role":"assistant", "text":"completed answer",
        "completionStatus":"finished_successfully", "endTurn":true
    })]);
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].message.is_final,
        "native successful completion plus endTurn must not require a channel"
    );
    for channel in ["analysis", "commentary"] {
        let rows = message_observations(&[json!({
            "id":"intermediate", "role":"assistant", "text":"intermediate text",
            "channel":channel, "completionStatus":"finished_successfully", "endTurn":true
        })]);
        assert!(
            !rows[0].message.is_final,
            "explicit intermediate channel stays non-final"
        );
    }
}

#[test]
fn review_regression_word_and_substring_terms_intersect_before_result_limit() {
    let mut connection = test_connection();
    let mut rows = (1..=40)
        .map(|number| fixture_message(number, "go go go go go"))
        .collect::<Vec<_>>();
    rows.push(fixture_message(41, "go xx_cache_suffix"));
    rows.push(fixture_message(42, "xx_cache_suffix alone"));
    upsert_complete_messages(&mut connection, "review-session", &rows).unwrap();
    for limit in [1, 5, 20] {
        let hits = search(&connection, "review-session", "go che_suf", limit, 0).unwrap();
        assert_eq!(
            hits.iter().map(|hit| hit.message_no).collect::<Vec<_>>(),
            [41],
            "one short word and one identifier substring must match the same row before LIMIT {limit}"
        );
    }
    upsert_complete_messages(
        &mut connection,
        "split-session",
        &[
            fixture_message(1, "go"),
            fixture_message(2, "xx_cache_suffix"),
        ],
    )
    .unwrap();
    assert!(
        search(&connection, "split-session", "go che_suf", 5, 0)
            .unwrap()
            .is_empty(),
        "terms in different messages must not become a per-message match"
    );
}

#[test]
fn review_regression_dated_excerpt_scrubs_complete_content_before_crop() {
    let mut connection = test_connection();
    // Deliberately synthetic: a long value makes a cropped excerpt lose the
    // assignment prefix needed by a scrubber that runs only after cropping.
    let synthetic = format!("{}fixture_secret_tail", "x".repeat(500));
    let text = format!("before password={synthetic} needle retained");
    upsert_complete_messages(
        &mut connection,
        "review-session",
        &[fixture_message(1, &text)],
    )
    .unwrap();
    let excerpt = dated_excerpt(
        &connection,
        "review-session",
        "needle",
        Some(1000),
        Some(2000),
    )
    .unwrap()
    .unwrap();
    assert!(
        !excerpt.contains("fixture_secret_tail"),
        "synthetic credential suffix leaked: {excerpt}"
    );
    assert!(
        !excerpt.contains(&"x".repeat(20)),
        "cropped synthetic credential leaked: {excerpt}"
    );
    assert!(
        excerpt.contains("[redacted]"),
        "whole source must be scrubbed before excerpt selection: {excerpt}"
    );
    assert!(
        excerpt.contains("‹needle›"),
        "public non-secret match remains highlighted: {excerpt}"
    );
}
