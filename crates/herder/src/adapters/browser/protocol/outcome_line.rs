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

/// Pure: the line around a call that writes into a chat. A rollout reads it so as not to stop herder between the two
/// (`herder-rollout`, `plan::sending`): a cut write ends as unknown.
pub(super) fn write_step(method: &str, step: &str) -> Option<String> {
    matches!(method, "sendMessage" | "createSession").then(|| format!("chatgpt write {step} method={method}"))
}

/// Pure: the line with the first eight characters of the chat it concerns (the caller's `sessionId`/`id`), when it names one;
/// enough to tell which chat a flood of refusals is about, never the chat itself.
pub(super) fn tagged(line: String, params: &Value) -> String {
    match tag_of(params) {
        Some(tag) => format!("{line} chat={tag}"),
        None => line,
    }
}

/// Pure: the eight-character tag of the chat a call concerns.
fn tag_of(params: &Value) -> Option<String> {
    let id = ["sessionId", "id", "session"].iter().find_map(|key| params[*key].as_str());
    // A draft key is `draft:<uuid>` (or `draft%3A…` once encoded): the tag is the uuid's start, not the prefix.
    id.map(|id| id.strip_prefix("chatgpt::").unwrap_or(id))
        .map(|id| ["draft:", "draft%3A", "draft%3a"].iter().find_map(|prefix| id.strip_prefix(prefix)).unwrap_or(id))
        .filter(|id| !id.is_empty())
        .map(|id| id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(8).collect())
}

/// Pure: the chat the call in flight concerns, for a refusal line (`held_chat=…`); empty when the call names none (a create).
pub(super) fn held_chat(params: &Value) -> String {
    tag_of(params).map(|tag| format!(" held_chat={tag}")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_refusal_names_the_chat_the_call_in_flight_holds() {
        assert_eq!(held_chat(&json!({"id": "chatgpt::6b2dceaf-52c8-83ea"})), " held_chat=6b2dceaf");
        assert_eq!(held_chat(&json!({"sessionId": "draft%3Ac50e5ece-d0b5"})), " held_chat=c50e5ece");
        assert_eq!(held_chat(&json!({"title": "x"})), "");
    }

    #[test]
    fn a_line_names_the_chat_by_its_first_eight_characters_only() {
        // A draft key shows the start of its uuid, not its prefix (live 23.12: every tag was `draft3A…`).
        assert_eq!(tagged("x".into(), &json!({"sessionId": "draft%3A6b26ccc5-cc68"})), "x chat=6b26ccc5");
        assert_eq!(tagged("x".into(), &json!({"sessionId": "chatgpt::draft:6b26ccc5-cc68"})), "x chat=6b26ccc5");
        let line = || "chatgpt rpc method=getSessionMessages error=Unavailable".to_owned();
        assert_eq!(tagged(line(), &json!({"sessionId": "chatgpt::6b26ccc5-cc68-83ed"})), format!("{} chat=6b26ccc5", line()));
        assert_eq!(tagged(line(), &json!({"id": "6b26ccc5-cc68"})), format!("{} chat=6b26ccc5", line()));
        assert_eq!(tagged(line(), &json!({})), line());
        assert_eq!(tagged(line(), &json!({"sessionId": ""})), line());
    }

    #[test]
    fn only_a_write_is_marked_at_both_ends() {
        assert_eq!(write_step("sendMessage", "begins").as_deref(), Some("chatgpt write begins method=sendMessage"));
        assert_eq!(write_step("createSession", "ends").as_deref(), Some("chatgpt write ends method=createSession"));
        assert_eq!(write_step("getSessionMessages", "begins"), None);
    }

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
