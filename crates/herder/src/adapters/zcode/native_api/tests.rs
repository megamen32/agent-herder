use super::*;
use serde_json::json;

fn snapshot(session: Value, messages: Value) -> Value {
    json!({"session": session, "messages": messages})
}

#[test]
fn snapshot_identity_requires_the_same_session_and_a_messages_array() {
    let cases = [
        (
            "matching",
            snapshot(json!({"sessionId": "s1"}), json!([])),
            "s1",
            true,
        ),
        (
            "other session",
            snapshot(json!({"sessionId": "s2"}), json!([])),
            "s1",
            false,
        ),
        ("missing session", json!({"messages": []}), "s1", false),
        (
            "messages not array",
            snapshot(json!({"sessionId": "s1"}), json!({})),
            "s1",
            false,
        ),
        ("null payload", Value::Null, "s1", false),
    ];
    for (name, payload, id, want) in cases {
        assert_eq!(snapshot_identity(&payload, id), want, "{name}");
    }
}

#[test]
fn snapshot_bytes_are_pretty_json_of_the_exact_payload_or_none() {
    let payload = snapshot(json!({"sessionId": "s1"}), json!([{"info": {}}]));
    let bytes = snapshot_bytes(&payload, "s1").expect("identity holds");
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(text.contains("\n  \"session\""), "two-space indent like TS");
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), payload);
    assert_eq!(snapshot_bytes(&payload, "s2"), None);
}

#[test]
fn primary_rows_win_only_when_non_empty_and_successful() {
    let cases: [(Result<Vec<u8>, &str>, Option<Vec<u8>>); 3] = [
        (Ok(vec![1]), Some(vec![1])),
        (Ok(vec![]), None),
        (Err("unavailable"), None),
    ];
    for (primary, want) in cases {
        assert_eq!(primary_rows(primary), want);
    }
}

#[test]
fn stored_rows_answer_only_when_the_native_read_has_none() {
    type Case = (Result<Vec<u8>, &'static str>, Option<Vec<u8>>, Result<Vec<u8>, &'static str>);
    let cases: [Case; 6] = [
        (Ok(vec![1]), Some(vec![2]), Ok(vec![1])),
        (Err("not active"), Some(vec![2]), Ok(vec![2])),
        (Err("not active"), Some(vec![]), Ok(vec![])),
        (Err("not active"), None, Err("not active")),
        (Ok(vec![]), Some(vec![2]), Ok(vec![2])),
        (Ok(vec![]), None, Ok(vec![])),
    ];
    for (native, stored, want) in cases {
        assert_eq!(or_stored(native, stored), want);
    }
}

#[test]
fn the_store_is_read_only_without_native_rows() {
    let cases: [(Result<Vec<u8>, &str>, bool); 3] =
        [(Ok(vec![1]), false), (Ok(vec![]), true), (Err("not active"), true)];
    for (native, want) in cases {
        assert_eq!(needs_stored(&native), want, "{native:?}");
    }
}
