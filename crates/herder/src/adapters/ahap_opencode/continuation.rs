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
