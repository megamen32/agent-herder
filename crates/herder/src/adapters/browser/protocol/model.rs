use super::RpcError;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

/// Optional model label for this send; only ChatGPT selects it in the page.
pub(super) fn send_model(options: &Value) -> Result<Option<&str>, RpcError> {
    match options.get("model") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(m)) if m.len() <= 200 => Ok(Some(m.as_str())),
        Some(_) => Err(RpcError::Invalid),
    }
}

#[test]
fn send_model_accepts_only_a_short_label() {
    assert_eq!(send_model(&json!({})).ok(), Some(None));
    assert_eq!(send_model(&json!({"model":null})).ok(), Some(None));
    assert_eq!(send_model(&json!({"model":"6.2 Sol Instant"})).ok(), Some(Some("6.2 Sol Instant")));
    assert!(send_model(&json!({"model":1})).is_err());
    assert!(send_model(&json!({"model":"x".repeat(201)})).is_err());
}
