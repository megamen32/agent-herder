//! Pure projections for the future Codex app-server AHAP edge.

use super::read::{NativeMessage, NativeMessageRole};
use serde_json::{Value, json};

/// Project the message fields that the native reader actually preserves.
pub fn message(message: &NativeMessage) -> Value {
    let role = match message.role {
        NativeMessageRole::User => "user",
        NativeMessageRole::Assistant => "assistant",
    };
    let parts = message
        .text
        .as_ref()
        .map_or_else(Vec::new, |text| vec![json!({"type":"text", "text":text})]);
    let mut result = json!({"id":message.id,"role":role,"parts":parts,"turnId":message.turn_id});
    if let Some(text) = &message.text {
        result["text"] = json!(text);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_native_identity_role_text_and_turn_without_inventing_phase() {
        for (role, expected) in [
            (NativeMessageRole::User, "user"),
            (NativeMessageRole::Assistant, "assistant"),
        ] {
            let value = message(&NativeMessage {
                id: "item".into(),
                role,
                text: Some("hello".into()),
                turn_id: "turn".into(),
            });
            assert_eq!(
                value,
                json!({"id":"item","role":expected,"text":"hello","parts":[{"type":"text","text":"hello"}],"turnId":"turn"})
            );
        }
        let value = message(&NativeMessage {
            id: "empty".into(),
            role: NativeMessageRole::User,
            text: None,
            turn_id: "turn".into(),
        });
        assert_eq!(
            value,
            json!({"id":"empty","role":"user","parts":[],"turnId":"turn"})
        );
    }
}
