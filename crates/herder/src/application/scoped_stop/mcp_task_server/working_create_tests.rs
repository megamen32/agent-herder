//! Working-create result tests.

use super::working_create_result;
use serde_json::json;

#[test]
fn a_created_child_is_reported_with_its_session_while_the_turn_runs() {
    let result = working_create_result("create-operation:1", Some("session:abc"));
    assert_ne!(result.is_error, Some(true));
    let content = result.structured_content.unwrap();
    assert_eq!(
        content["create"],
        json!({"effect":"confirmed","session_ref":"session:abc"})
    );
    assert_eq!(content["prompt"]["effect"], "pending");
    assert_eq!(content["task_ref"], "create-operation:1");
}

#[test]
fn a_create_without_a_session_yet_can_be_read_again_with_the_same_key() {
    let result = working_create_result("create-operation:1", None);
    assert_eq!(result.is_error, Some(true));
    let content = result.structured_content.unwrap();
    assert_eq!(content["code"], "create_pending");
    assert_eq!(content["retry"], "safe_same_key");
}
