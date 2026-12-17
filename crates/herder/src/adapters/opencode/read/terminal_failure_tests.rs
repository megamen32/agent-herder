use super::super::*;
use serde_json::{Value, json};

#[test]
fn runner_input_ids_survive_projection_without_inventing_parent() {
    let message = json!({"type":"assistant","id":"assistant","executionTurnID":"turn","inputMessageIDs":["user","steer"],
        "time":{"created":1,"completed":2},"content":[],"finish":"stop"});
    let projected = serde_json::to_value(project_message(serde_json::from_value(message).unwrap()).unwrap()).unwrap();
    assert_eq!(projected["input_message_ids"], json!(["user","steer"]));
    assert_eq!(projected["execution_turn_id"], "turn");
    assert_eq!(projected["parent_id"], Value::Null);
}

#[test]
fn isolated_runner_http_payload_survives_projection() {
    let Ok(path) = std::env::var("HERDER_NATIVE_OWNERSHIP_FIXTURE") else { return };
    let fixture: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let receipt = fixture["receipt"].as_str().unwrap();
    let rows: Vec<Value> = fixture["body"]["data"].as_array().unwrap().iter()
        .filter_map(|row| project_message(serde_json::from_value(row.clone()).unwrap()))
        .map(|row| serde_json::to_value(row).unwrap()).collect();
    assert!(rows.iter().any(|row| row["role"] == "user" && row["id"] == receipt));
    assert!(rows.iter().any(|row| row["phase"] == "stop" && row["input_message_ids"] == json!([receipt])));
    if let Ok(path) = std::env::var("HERDER_PROJECTED_OWNERSHIP_FIXTURE") {
        std::fs::write(path, serde_json::to_vec(&json!({"receipt":receipt,"messages":rows})).unwrap()).unwrap();
    }
}

fn projected(completed: Option<f64>, running: bool, error: Option<Value>) -> Value {
    let message = json!({
        "type": "assistant", "id": "assistant", "parentID": "user",
        "time": {"created": 1, "completed": completed},
        "content": [{"type": "tool", "state": {"status": if running { "running" } else { "completed" }}}],
        "finish": "stop", "error": error
    });
    let page = OpenCodeSessionMessages {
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
