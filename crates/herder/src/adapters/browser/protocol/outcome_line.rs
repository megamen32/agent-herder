//! One native-diag line for every call of the browser runner that did not simply succeed. The wire answer
//! hides the cause (`remote_error`, `outcome_unknown`); this line keeps it, with nothing of the chat itself.
use super::{RpcError, Value};

/// `None` for an ordinary success. Only method names, error kinds and reason codes appear.
pub(super) fn of(method: &str, result: &Result<Value, RpcError>) -> Option<String> {
    match result {
        Err(error) => Some(format!("chatgpt rpc method={method} error={error:?}")),
        Ok(value) if value["admissionUnknown"] == true => Some(format!("chatgpt rpc method={method} outcome=unknown")),
        Ok(value) if value["notSubmitted"] == true => {
            Some(format!("chatgpt rpc method={method} outcome=not_submitted reason={}", value["reason"].as_str().unwrap_or("-")))
        }
        Ok(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_failed_call_leaves_its_method_and_cause_and_a_success_leaves_nothing() {
        for (result, expected) in [
            (Err(RpcError::Unavailable), Some("chatgpt rpc method=createSession error=Unavailable")),
            (Ok(json!({"ok": true, "admitted": true})), None),
            (Ok(json!({"ok": false, "admissionUnknown": true})), Some("chatgpt rpc method=createSession outcome=unknown")),
            (Ok(json!({"ok": false, "notSubmitted": true, "reason": "page"})), Some("chatgpt rpc method=createSession outcome=not_submitted reason=page")),
            (Ok(json!({"ok": false, "notSubmitted": true})), Some("chatgpt rpc method=createSession outcome=not_submitted reason=-")),
        ] {
            assert_eq!(of("createSession", &result).as_deref(), expected, "{result:?}");
        }
    }
}
