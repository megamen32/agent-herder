use super::native_reference_unavailable;
use rmcp::model::CallToolResponse;

#[test]
fn unavailable_native_reference_does_not_disclose_startup_reason() {
    let CallToolResponse::Complete(result) = native_reference_unavailable(false, Some("secret"))
    else {
        panic!("expected a complete refusal")
    };
    let content = result.structured_content.unwrap();
    assert_eq!(content["code"], "session_unavailable");
    assert!(content.get("reason").is_none());
    let CallToolResponse::Complete(result) = native_reference_unavailable(true, Some("detail"))
    else {
        panic!("expected a complete refusal")
    };
    assert_eq!(result.structured_content.unwrap()["reason"], "detail");
}
