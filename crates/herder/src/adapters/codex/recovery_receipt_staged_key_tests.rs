use super::{staged_recovery_key, superseding_interruption};
#[test]
fn only_exact_staged_keys_use_failed_receipt_reconciliation() {
    let digest = "a".repeat(64);
    assert!(staged_recovery_key(&format!(
        "codex-recovery:{digest}:primary"
    )));
    assert!(staged_recovery_key(&format!(
        "codex-recovery:{digest}:fallback:2"
    )));
    for key in [
        format!("codex-recovery:{digest}"),
        format!("codex-recovery:{digest}:primary:x"),
        format!("codex-recovery:{digest}:primary:2:3"),
        "key".into(),
    ] {
        assert!(!staged_recovery_key(&key));
    }
}

#[test]
fn interrupted_turn_can_be_reconciled_with_its_completed_continuation() {
    let old = serde_json::json!({"id":"old","status":"interrupted"});
    let latest = serde_json::json!({"id":"new","status":"completed","rootTurnId":"new"});
    assert!(superseding_interruption(&old, &latest));
    assert!(!superseding_interruption(
        &old,
        &serde_json::json!({"id":"new","status":"inProgress","rootTurnId":"new"})
    ));
}
