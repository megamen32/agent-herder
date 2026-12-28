use super::*;
use crate::application::scoped_stop::wait_automation::NativeTurnStatus;

#[test]
fn zcode_cold_preparation_requires_exact_marker_and_bound_native_proof() {
    let capabilities = json!({"deliveryModes":["queue"],"methods":["getQueuedContinuationState"],
        "nativeAutomaticContinuation":"cold-queue-subscription-v1"});
    assert!(automatic_continuation_supported("zcode", &capabilities));
    for missing in ["deliveryModes", "methods", "nativeAutomaticContinuation"] {
        let mut value = capabilities.clone();
        value.as_object_mut().unwrap().remove(missing);
        assert!(!automatic_continuation_supported("zcode", &value));
    }
    let observed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let exact = json!({"status":"error","meta":{"nativeLoaded":false,"nativeStateObserved":false,
        "nativeColdContinuation":{"contract":"cold-queue-subscription-v1","state":"cold_preparable",
            "sessionId":"native-exact","fingerprint":"a".repeat(64),"observedAtMs":observed}}});
    assert!(zcode_cold_preparable(&exact, "native-exact"));
    assert!(!zcode_cold_preparable(&exact, "native-other"));
    for (field, replacement) in [
        ("contract", json!("unknown")),
        ("state", json!("idle")),
        ("fingerprint", json!("g".repeat(64))),
        ("fingerprint", json!("a")),
        ("observedAtMs", json!(0)),
        ("observedAtMs", json!(-1)),
    ] {
        let mut value = exact.clone();
        value["meta"]["nativeColdContinuation"][field] = replacement;
        assert!(!zcode_cold_preparable(&value, "native-exact"));
    }
    for field in ["nativeLoaded", "nativeStateObserved"] {
        let mut value = exact.clone();
        value["meta"][field] = json!(true);
        assert!(!zcode_cold_preparable(&value, "native-exact"));
    }
}
#[test]
fn opencode_queue_and_absent_marker_never_prove_automatic_continuation() {
    for capabilities in [
        json!({}),
        json!({"nativeProtocol":"v2","deliveryModes":["queue","steer","start"]}),
        json!({"nativeProtocol":"v22","deliveryModes":["start"]}),
        json!({"nativeProtocol":"v2","nativeAutomaticContinuation":"unsupported-no-idle-admission-v1"}),
    ] {
        assert!(!automatic_continuation_supported("opencode", &capabilities));
    }
    assert!(automatic_continuation_supported(
        "opencode",
        &json!({
            "nativeProtocol":"v2", "deliveryModes":["queue"],
            "nativeAutomaticContinuation":"synthetic-queue-v1"
        })
    ));
    for unsupported in [
        json!({"nativeProtocol":"v22","deliveryModes":["queue"],"nativeAutomaticContinuation":"synthetic-queue-v1"}),
        json!({"nativeProtocol":"v2","deliveryModes":["start"],"nativeAutomaticContinuation":"synthetic-queue-v1"}),
        json!({"deliveryModes":["queue"],"nativeAutomaticContinuation":"synthetic-queue-v1"}),
    ] {
        assert!(!automatic_continuation_supported("opencode", &unsupported));
    }
    assert!(automatic_continuation_supported("codex", &json!({})));
    assert!(!automatic_continuation_supported(
        "codex",
        &json!({"nativeAutomaticContinuation":"unsupported-no-idle-admission-v1"})
    ));
}
#[test]
fn synthetic_receipt_requires_exact_native_type_session_key_and_digest() {
    let key = "process-wake:exact-key";
    let session = "ses_exact";
    let binding =
        serde_json::to_vec(&("herder-opencode-synthetic-queue-v1", session, key)).unwrap();
    let id = format!(
        "msg_herderauto{}",
        Sha256::digest(binding)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    let row = json!({"id":id,"nativeMessageId":id,"role":"system",
        "nativeInputType":"synthetic","inputId":key,"sessionId":session});
    assert!(is_opencode_synthetic_input(&row, session));
    assert_eq!(
        recovered_message_id(&json!([row.clone()]), session, key, "opencode"),
        Some(id)
    );
    assert_eq!(
        recovered_message_id(&json!([row.clone()]), session, key, "codex"),
        None
    );
    for (field, value) in [
        ("nativeInputType", json!("other")),
        ("id", json!("msg_other")),
        ("nativeMessageId", json!("msg_other")),
        ("inputId", json!("different-key")),
        ("sessionId", json!("ses_other")),
        ("role", json!("assistant")),
    ] {
        let mut invalid = row.clone();
        invalid[field] = value;
        assert!(!is_opencode_synthetic_input(&invalid, session));
        assert_eq!(
            recovered_message_id(&json!([invalid]), session, key, "opencode"),
            None
        );
    }
}
#[test]
fn native_turn_requires_exact_identity_and_explicit_status() {
    let base = json!({"id":"child","harness":"codex","status":"idle",
        "meta":{"nativeLastTurn":{"turnId":"turn-1","status":"failed"}}});
    assert_eq!(
        exact_native_turn(&base, "child", "codex").unwrap().status,
        NativeTurnStatus::Failed
    );
    assert!(exact_native_turn(&base, "other", "codex").is_none());
    assert!(exact_native_turn(&base, "child", "other").is_none());
    for (path, value) in [
        ("nativeStateObserved", json!(false)),
        ("nativeTurnStateUnavailable", json!(true)),
        ("nativeSessionId", json!("other")),
    ] {
        let mut rejected = base.clone();
        rejected["meta"][path] = value;
        assert!(exact_native_turn(&rejected, "child", "codex").is_none());
    }
    let idle = json!({"id":"child","harness":"codex","status":"idle"});
    assert!(exact_native_turn(&idle, "child", "codex").is_none());
    let mut ambiguous = base;
    ambiguous["nativeLastTurn"] = json!({"turnId":"another","status":"completed"});
    assert!(exact_native_turn(&ambiguous, "child", "codex").is_none());
}
