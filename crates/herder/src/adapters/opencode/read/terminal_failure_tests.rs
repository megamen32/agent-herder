use super::super::*;
use serde_json::{Value, json};

fn projected(completed: Option<f64>, running: bool, error: Option<Value>) -> Value {
    let message = json!({
        "type": "assistant", "id": "assistant", "parentID": "user",
        "time": {"created": 1, "completed": completed},
        "content": [{"type": "tool", "state": {"status": if running { "running" } else { "completed" }}}],
        "finish": "stop", "error": error
    });
    let page = OpenCodeSessionMessages {
        complete: true,
        session_id: "session".into(),
        messages: vec![project_message(serde_json::from_value(message).unwrap()).unwrap()],
        previous: None,
        next: None,
    };
    serde_json::to_value(page).unwrap()["messages"][0].clone()
}

#[test]
fn terminal_failure_is_bounded_and_only_for_completed_assistants() {
    let error = json!({"statusCode": 401, "message": "Bearer secret https://example.com\nprivate", "headers": {"authorization": "secret"}});
    let failed = projected(Some(2.0), false, Some(error.clone()));
    assert_eq!(
        failed["terminal_failure"],
        json!({"cause": "auth", "httpStatus": 401})
    );
    assert_eq!(failed["parent_id"], "user");
    let broken_off = json!({"type": "aborted", "message": "Step interrupted"});
    assert_eq!(
        projected(Some(2.0), false, Some(broken_off))["terminal_failure"],
        json!({"cause": "other", "httpStatus": null, "interrupted": true})
    );
    for private in [
        "secret",
        "example.com",
        "private",
        "headers",
        "running_tool",
        "activity",
        "error",
    ] {
        assert!(!failed.to_string().contains(private));
    }
    for message in [
        projected(Some(2.0), false, None),
        projected(None, false, Some(error.clone())),
        projected(Some(2.0), true, Some(error)),
    ] {
        assert!(message.get("terminal_failure").is_none());
    }
}
