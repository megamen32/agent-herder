use super::*;
pub(super) fn automatic_continuation_supported(harness: &str, capabilities: &Value) -> bool {
    let admission = capabilities
        .get("nativeAutomaticContinuation")
        .and_then(Value::as_str);
    if harness == "opencode" {
        capabilities.get("nativeProtocol").and_then(Value::as_str) == Some("v2")
            && admission == Some("synthetic-queue-v1")
            && capabilities
                .get("deliveryModes")
                .and_then(Value::as_array)
                .is_some_and(|modes| modes.iter().any(|mode| mode.as_str() == Some("queue")))
    } else if harness == "zcode" {
        admission == Some("cold-queue-subscription-v1")
            && capabilities
                .get("deliveryModes")
                .and_then(Value::as_array)
                .is_some_and(|modes| modes.iter().any(|mode| mode.as_str() == Some("queue")))
            && capabilities
                .get("methods")
                .and_then(Value::as_array)
                .is_some_and(|methods| {
                    methods
                        .iter()
                        .any(|method| method.as_str() == Some("getQueuedContinuationState"))
                })
    } else {
        admission != Some("unsupported-no-idle-admission-v1")
    }
}
/// A browser chat whose tab is closed: its activity cannot be observed, but a send opens the chat in a tab
/// of its own, so it may be queued to (the adapter checks the page itself before it writes).
pub(super) fn chatgpt_cold_openable(value: &Value, harness: &str) -> bool {
    harness == "chatgpt"
        && value.get("status").and_then(Value::as_str) == Some("unknown")
        && value.pointer("/meta/noOpenTab").and_then(Value::as_bool) == Some(true)
}

/// The status of a browser chat that could not be read (the runner's own pause between reads, a stalled read):
/// the same answer as for a chat without an open tab, so a queued send stays possible. The runner's preflight
/// on the page still refuses a chat whose turn is running; no idle state is guessed.
pub(super) fn unreadable_chatgpt_status(harness: &str, id: &str) -> Option<Value> {
    (harness == "chatgpt").then(|| serde_json::json!({"id": id, "harness": harness, "status": "unknown", "meta": {"noOpenTab": true, "statusUnreadable": true}}))
}

#[test]
fn only_a_browser_chat_is_opened_without_its_status() {
    for (harness, opens) in [("chatgpt", true), ("opencode", false), ("zcode", false), ("zai", false)] {
        let value = unreadable_chatgpt_status(harness, "c");
        assert_eq!(value.is_some(), opens, "{harness}");
        if let Some(value) = value {
            assert!(chatgpt_cold_openable(&value, harness));
        }
    }
}

#[test]
fn table_only_a_closed_chatgpt_chat_is_cold_openable() {
    use serde_json::json;
    for (harness, value, expected) in [
        ("chatgpt", json!({"status":"unknown","meta":{"noOpenTab":true}}), true),
        ("chatgpt", json!({"status":"unknown","meta":{"noOpenTab":false}}), false),
        ("chatgpt", json!({"status":"unknown","meta":{}}), false),
        ("chatgpt", json!({"status":"running","meta":{"noOpenTab":true}}), false),
        ("chatgpt", json!({"status":"idle","meta":{"noOpenTab":true}}), false),
        ("zai", json!({"status":"unknown","meta":{"noOpenTab":true}}), false),
        ("codex", json!({"status":"unknown","meta":{"noOpenTab":true}}), false),
    ] {
        assert_eq!(chatgpt_cold_openable(&value, harness), expected, "{harness} {value}");
    }
}

pub(super) fn zcode_cold_preparable(value: &Value, session_id: &str) -> bool {
    value.pointer("/meta/nativeLoaded").and_then(Value::as_bool) == Some(false)
        && value
            .pointer("/meta/nativeStateObserved")
            .and_then(Value::as_bool)
            == Some(false)
        && value
            .pointer("/meta/nativeColdContinuation/contract")
            .and_then(Value::as_str)
            == Some("cold-queue-subscription-v1")
        && value
            .pointer("/meta/nativeColdContinuation/state")
            .and_then(Value::as_str)
            == Some("cold_preparable")
        && value
            .pointer("/meta/nativeColdContinuation/sessionId")
            .and_then(Value::as_str)
            == Some(session_id)
        && value
            .pointer("/meta/nativeColdContinuation/fingerprint")
            .and_then(Value::as_str)
            .is_some_and(|hash| {
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
        && value
            .pointer("/meta/nativeColdContinuation/observedAtMs")
            .and_then(Value::as_u64)
            .is_some_and(|observed| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .is_some_and(|now| {
                        observed > 0
                            && u128::from(observed) <= now.as_millis()
                            && now.as_millis() - u128::from(observed) <= 10_000
                    })
            })
}
