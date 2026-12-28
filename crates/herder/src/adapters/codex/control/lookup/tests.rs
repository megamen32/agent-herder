use super::{PageDecision, decide_page, is_transient_lookup_error};
use crate::adapters::codex::connection::RpcError;
use serde_json::{Value, json};
use std::collections::HashSet;

fn user_message(turn_id: Option<&str>, client_id: &str) -> Value {
    let mut row = json!({"item": {"type": "userMessage", "clientId": client_id}});
    if let Some(turn_id) = turn_id {
        row["turnId"] = Value::String(turn_id.to_owned());
    }
    row
}

fn page(rows: Vec<Value>, next_cursor: Option<&str>) -> Value {
    let mut page = json!({"data": rows});
    if let Some(next_cursor) = next_cursor {
        page["nextCursor"] = Value::String(next_cursor.to_owned());
    }
    page
}

fn seen(cursors: &[&str]) -> HashSet<String> {
    cursors.iter().map(|cursor| (*cursor).to_owned()).collect()
}

#[test]
fn a_page_without_data_is_invalid() {
    assert_eq!(
        decide_page(&json!({}), "key", None, &HashSet::new()),
        PageDecision::Invalid("missing data array".into())
    );
}

#[test]
fn a_page_with_data_that_is_not_an_array_is_invalid() {
    assert_eq!(
        decide_page(&json!({"data": {}}), "key", None, &HashSet::new()),
        PageDecision::Invalid("missing data array".into())
    );
}

#[test]
fn a_row_without_an_item_is_invalid() {
    assert_eq!(
        decide_page(&page(vec![json!({})], None), "key", None, &HashSet::new()),
        PageDecision::Invalid("item row omitted item".into())
    );
}

#[test]
fn rows_of_another_type_are_ignored() {
    let row = json!({"item": {"type": "assistantMessage", "clientId": "key"}});
    assert_eq!(
        decide_page(&page(vec![row], None), "key", None, &HashSet::new()),
        PageDecision::NotFound
    );
}

#[test]
fn rows_of_another_request_are_ignored() {
    let row = user_message(Some("turn-1"), "other-key");
    assert_eq!(
        decide_page(&page(vec![row], None), "key", None, &HashSet::new()),
        PageDecision::NotFound
    );
}

#[test]
fn a_match_without_a_turn_id_is_invalid() {
    let row = user_message(None, "key");
    assert_eq!(
        decide_page(&page(vec![row], None), "key", None, &HashSet::new()),
        PageDecision::Invalid("matching user message omitted turnId".into())
    );
}

#[test]
fn a_match_with_an_empty_turn_id_is_invalid() {
    let row = user_message(Some(""), "key");
    assert_eq!(
        decide_page(&page(vec![row], None), "key", None, &HashSet::new()),
        PageDecision::Invalid("matching user message omitted turnId".into())
    );
}

#[test]
fn a_match_with_a_non_text_turn_id_is_invalid() {
    let row = json!({"turnId": 7, "item": {"type": "userMessage", "clientId": "key"}});
    assert_eq!(
        decide_page(&page(vec![row], None), "key", None, &HashSet::new()),
        PageDecision::Invalid("matching user message omitted turnId".into())
    );
}

#[test]
fn a_single_match_is_found_on_the_last_page() {
    let row = user_message(Some("turn-1"), "key");
    assert_eq!(
        decide_page(&page(vec![row], None), "key", None, &HashSet::new()),
        PageDecision::Found("turn-1".into())
    );
}

#[test]
fn a_page_without_a_match_is_not_found() {
    assert_eq!(
        decide_page(&page(vec![], None), "key", None, &HashSet::new()),
        PageDecision::NotFound
    );
}

#[test]
fn a_match_from_an_earlier_page_is_found_on_the_last_page() {
    let row = user_message(Some("turn-1"), "key");
    assert_eq!(
        decide_page(&page(vec![row], None), "key", Some("turn-1"), &HashSet::new()),
        PageDecision::Found("turn-1".into())
    );
}

#[test]
fn another_turn_for_the_same_request_is_ambiguous() {
    let row = user_message(Some("turn-2"), "key");
    assert_eq!(
        decide_page(&page(vec![row], None), "key", Some("turn-1"), &HashSet::new()),
        PageDecision::Ambiguous
    );
}

#[test]
fn two_turns_for_the_same_request_in_one_page_are_ambiguous() {
    let rows = page(
        vec![
            user_message(Some("turn-1"), "key"),
            user_message(Some("turn-2"), "key"),
        ],
        None,
    );
    assert_eq!(
        decide_page(&rows, "key", None, &HashSet::new()),
        PageDecision::Ambiguous
    );
}

#[test]
fn a_page_with_a_cursor_continues() {
    assert_eq!(
        decide_page(&page(vec![], Some("cursor-1")), "key", None, &HashSet::new()),
        PageDecision::Continue {
            cursor: "cursor-1".into(),
            matched_turn: None,
        }
    );
}

#[test]
fn a_page_with_a_cursor_carries_the_matched_turn() {
    let row = user_message(Some("turn-1"), "key");
    assert_eq!(
        decide_page(&page(vec![row], Some("cursor-1")), "key", None, &HashSet::new()),
        PageDecision::Continue {
            cursor: "cursor-1".into(),
            matched_turn: Some("turn-1".into()),
        }
    );
}

#[test]
fn a_repeated_cursor_is_invalid() {
    assert_eq!(
        decide_page(
            &page(vec![], Some("cursor-1")),
            "key",
            None,
            &seen(&["cursor-1"])
        ),
        PageDecision::Invalid("repeated pagination cursor".into())
    );
}

#[test]
fn an_empty_cursor_ends_the_search() {
    assert_eq!(
        decide_page(&page(vec![], Some("")), "key", None, &HashSet::new()),
        PageDecision::NotFound
    );
}

#[test]
fn a_non_text_cursor_ends_the_search() {
    assert_eq!(
        decide_page(&json!({"data": [], "nextCursor": 5}), "key", None, &HashSet::new()),
        PageDecision::NotFound
    );
}

#[test]
fn a_null_cursor_ends_the_search() {
    assert_eq!(
        decide_page(&json!({"data": [], "nextCursor": null}), "key", None, &HashSet::new()),
        PageDecision::NotFound
    );
}

#[test]
fn the_unsupported_answer_is_transient() {
    let error = RpcError::Remote {
        request_id: 7,
        code: Some(-32601),
        message: "thread/items/list is not supported yet".into(),
    };
    assert!(is_transient_lookup_error(&error));
}

#[test]
fn another_message_with_the_same_code_is_not_transient() {
    let error = RpcError::Remote {
        request_id: 7,
        code: Some(-32601),
        message: "another refusal".into(),
    };
    assert!(!is_transient_lookup_error(&error));
}

#[test]
fn the_same_message_with_another_code_is_not_transient() {
    let error = RpcError::Remote {
        request_id: 7,
        code: Some(-32600),
        message: "thread/items/list is not supported yet".into(),
    };
    assert!(!is_transient_lookup_error(&error));
}

#[test]
fn a_missing_code_is_not_transient() {
    let error = RpcError::Remote {
        request_id: 7,
        code: None,
        message: "thread/items/list is not supported yet".into(),
    };
    assert!(!is_transient_lookup_error(&error));
}

#[test]
fn a_transport_error_is_not_transient() {
    assert!(!is_transient_lookup_error(&RpcError::NotRunning));
}
