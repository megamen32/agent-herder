use herder::{
    adapters::opencode::control::OpenCodeSessionControl,
    domain::adapter::{NativeReceipt, ReadError},
};
use reqwest::{Method, StatusCode};
use serde_json::Value;

pub(super) async fn contains(
    control: &OpenCodeSessionControl,
    receipt: &NativeReceipt,
) -> Result<bool, ReadError> {
    let target = &receipt.target;
    if target.instance != *control.connection().instance() {
        return Err(ReadError("OpenCode inbox target mismatch".into()));
    }
    let response = control
        .connection()
        .request(
            "herder-owner-inbox",
            Method::GET,
            &format!("/api/session/{}/inbox", target.native_session_id),
        )
        .map_err(|error| ReadError(error.to_string()))?
        .send()
        .await
        .map_err(|error| ReadError(error.to_string()))?;
    if response.status() != StatusCode::OK {
        return Err(ReadError("OpenCode inbox unavailable".into()));
    }
    let value: Value = response
        .json()
        .await
        .map_err(|error| ReadError(error.to_string()))?;
    Ok(matches_inbox(
        &value,
        &target.native_session_id,
        &receipt.native_id,
    ))
}

fn matches_inbox(value: &Value, session: &str, message: &str) -> bool {
    value["data"].as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item["id"] == message
                && item["sessionID"] == session
                && item["type"] == "user"
                && item["delivery"] == "queue"
        })
    })
}

#[test]
fn only_the_exact_pending_user_message_proves_admission() {
    use serde_json::json;
    let value = json!({"data":[{"id":"msg_123", "sessionID":"ses_123", "type":"user", "delivery":"queue"}]});
    assert!(matches_inbox(&value, "ses_123", "msg_123"));
    assert!(!matches_inbox(&value, "ses_other", "msg_123"));
    assert!(!matches_inbox(&value, "ses_123", "msg_other"));
    assert!(!matches_inbox(
        &json!({"data":[{"id":"msg_123","sessionID":"ses_123","type":"synthetic"}]}),
        "ses_123",
        "msg_123"
    ));
    assert!(!matches_inbox(
        &json!({"data":[{"id":"msg_123","sessionID":"ses_123","type":"user","delivery":"steer"}]}),
        "ses_123",
        "msg_123"
    ));
    assert!(!matches_inbox(&json!({"data":null}), "ses_123", "msg_123"));
}
