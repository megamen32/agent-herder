//! Verification of terminal repair evidence.
use super::*;

pub(super) fn verify_terminal_repair(
    bridge: &Bridge,
    mapping: &ProjectMapping,
    evidence: &Evidence,
    state: &Value,
    effects: &Value,
    guard: &GuardEvidence,
) -> Result<()> {
    let directory = bridge.resource_dir(mapping)?.join("compat-guards");
    let intent_path = directory.join(format!("{}.ts-repair.intent.json", guard.guard_id));
    let receipt_path = directory.join(format!("{}.ts-repair.receipt.json", guard.guard_id));
    let intent_exists = receipt_present(&intent_path)?;
    let receipt_exists = receipt_present(&receipt_path)?;
    if !intent_exists && !receipt_exists {
        return equal(effects, "/repair", Value::Null);
    }
    if !intent_exists || !receipt_exists {
        return Err(fail("repair_effect_not_terminal"));
    }
    let repair = effects.get("repair").ok_or_else(invalid)?;
    let intent_pin = value_pin(repair, "/intent")?;
    let receipt_pin = value_pin(repair, "/receipt")?;
    if intent_pin.path != intent_path || receipt_pin.path != receipt_path {
        return Err(fail("repair_effect_not_terminal"));
    }
    let intent: Value = json_pin(&intent_pin)?;
    let receipt: Value = json_pin(&receipt_pin)?;
    equal(&intent, "/version", json!(1))?;
    equal(&receipt, "/version", json!(1))?;
    equal(
        &intent,
        "/kind",
        json!("herder-project-release-ts-repair-intent-v1"),
    )?;
    equal(
        &receipt,
        "/kind",
        json!("herder-project-release-ts-repair-receipt-v1"),
    )?;
    equal(&intent, "/guard", json!(guard))?;
    equal(
        &intent,
        "/repair_id",
        json!(format!("{}:ts-repair", guard.guard_id)),
    )?;
    equal(&intent, "/job_id", json!(evidence.job_id))?;
    bounded_id(&intent, "/request_key")?;
    equal(&receipt, "/intent", json!(intent_pin))?;
    for key in [
        "repair_id",
        "request_key",
        "job_id",
        "evidence",
        "operator",
        "old_process",
        "started_at_unix_ms",
    ] {
        equal(
            &receipt,
            &format!("/{key}"),
            intent.get(key).cloned().ok_or_else(invalid)?,
        )?;
    }
    let result: repair::SystemctlResult =
        serde_json::from_value(receipt.get("systemctl").cloned().ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
    if !result.spawned
        || result.exit_code != Some(0)
        || result.signal.is_some()
        || result.timed_out
        || result.error_code.is_some()
        || !valid_hash(&result.stdout_sha256)
        || !valid_hash(&result.stderr_sha256)
    {
        return Err(fail("repair_effect_not_terminal"));
    }
    let started = unsigned_at(&intent, "/started_at_unix_ms")?;
    let finished = unsigned_at(&receipt, "/finished_at_unix_ms")?;
    if started < guard.started_at_seconds.saturating_mul(1000)
        || finished < started
        || finished > now_ms()? + 5000
    {
        return Err(fail("repair_effect_not_terminal"));
    }
    let old = process_from_value(intent.get("old_process").ok_or_else(invalid)?)?;
    require_dead(&old)?;
    artifact_pin(&value_pin(&intent, "/operator")?)?;
    let repair_evidence = pinned_value(&intent, "/evidence")?;
    equal(&repair_evidence, "/version", json!(1))?;
    equal(
        &repair_evidence,
        "/kind",
        json!("herder-project-release-ts-repair-v1"),
    )?;
    equal(&repair_evidence, "/job_id", json!(evidence.job_id))?;
    equal(
        &repair_evidence,
        "/guard_intent",
        json!(evidence.guard_intent),
    )?;
    equal(
        &repair_evidence,
        "/binding_sha256",
        json!(evidence.binding_sha256),
    )?;
    equal(
        &repair_evidence,
        "/repair_plan",
        intent["repair_plan"].clone(),
    )?;
    let repair_state_pin = value_pin(&repair_evidence, "/state")?;
    if repair_state_pin.sha256 != evidence.state.sha256 {
        return Err(fail("job_state_mismatch"));
    }
    let repair_state: Value = json_pin(&repair_state_pin)?;
    if &repair_state != state {
        return Err(fail("job_state_mismatch"));
    }
    let _: Value = pinned_value(&intent, "/repair_plan")?;
    let observation = pinned_value(repair, "/observation")?;
    for (key, value) in [
        ("/version", json!(1)),
        ("/kind", json!("herder-canonical-ts-repair-observation-v1")),
        ("/job_id", json!(evidence.job_id)),
        ("/original_outcome", json!("unknown")),
        ("/binding_resolved", json!(false)),
        ("/requires_reconciliation", json!(true)),
        ("/operational_readiness", json!(false)),
        ("/native_receipt", json!(receipt_pin)),
    ] {
        equal(&observation, key, value)?;
    }
    let original = value_pin(&observation, "/original_state")?;
    if original.sha256 != evidence.state.sha256 {
        return Err(fail("job_state_mismatch"));
    }
    let _: Value = json_pin(&original)?;
    Ok(())
}
