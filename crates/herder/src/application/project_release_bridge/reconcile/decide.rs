//! Verification of the reconciliation decision against evidence.
use super::*;

pub(super) fn verify_decision(
    evidence: &Evidence,
    request: &ReconcileRequest,
    bridge: &Bridge,
    mapping: &ProjectMapping,
    guard: &GuardEvidence,
    decision: Decision,
) -> Result<()> {
    let config = &bridge.config;
    let current = now_ms()?;
    if evidence.version != 1
        || evidence.kind != "herder-project-release-reconciliation-v1"
        || evidence.outcome != decision.outcome()
        || evidence.job_id.is_empty()
        || evidence.job_id.len() > 256
        || evidence.validated_at_unix_ms > current + 5000
        || current.saturating_sub(evidence.validated_at_unix_ms) > 60000
    {
        return Err(fail("candidate_evidence_invalid_or_stale"));
    }
    canonical_directory(&evidence.job_dir).map_err(unavailable)?;
    if evidence.state.path != evidence.job_dir.join("state.json") {
        return Err(fail("job_state_mismatch"));
    }
    let state: Value = json_pin(&evidence.state)?;
    equal(&state, "/job_id", json!(evidence.job_id))?;
    equal(&state, "/job_dir", json!(evidence.job_dir))?;
    equal(&state, "/coordinator", json!(evidence.coordinator))?;
    equal(
        &state,
        "/release_identity/project",
        json!(request.proof.project),
    )?;
    equal(
        &state,
        "/release_identity/owner",
        json!(request.proof.owner),
    )?;
    equal(
        &state,
        "/release_identity/fence",
        json!(request.proof.fence),
    )?;
    equal(
        &state,
        "/deployment_target",
        json!(request.proof.deployment_target),
    )?;
    equal(&state, "/release_state", json!(config.ledger))?;
    if !matches!(
        state.get("phase").and_then(Value::as_str),
        Some("unknown" | "awaiting_restart" | "awaiting_consumer" | "verified")
    ) || state
        .get("created_at_unix_ms")
        .and_then(Value::as_u64)
        .is_none_or(|v| v < guard.started_at_seconds.saturating_mul(1000))
    {
        return Err(fail("job_state_mismatch"));
    }
    if decision == Decision::Failed {
        equal(&state, "/phase", json!("unknown"))?;
        if state.get("canonical_reconciliation").is_some() {
            return Err(fail("different_terminal_receipt"));
        }
    }
    require_dead(&evidence.coordinator)?;
    let selector = PathBuf::from(text_at(&state, "/selector")?);
    let launcher = PathBuf::from(text_at(&state, "/launcher")?);
    let occupancy_path = selector.parent().ok_or_else(invalid)?.join(format!(
        ".{}.process-leases-rollout.json",
        selector
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(invalid)?
    ));
    if evidence.occupancy.path != occupancy_path {
        return Err(fail("occupancy_mismatch"));
    }
    let occupancy: Value = json_pin(&evidence.occupancy)?;
    equal(&occupancy, "/phase", json!("active"))?;
    equal(&occupancy, "/job_id", json!(evidence.job_id))?;
    equal(&occupancy, "/job_dir", json!(evidence.job_dir))?;
    equal(&occupancy, "/selector", json!(selector))?;
    let paired: Value = json_pin(&evidence.paired_proof)?;
    equal(&paired, "/version", json!(1))?;
    equal(&paired, "/kind", json!(decision.paired_kind()))?;
    equal(&paired, "/outcome", json!(decision.outcome()))?;
    equal(&paired, "/complete", json!(true))?;
    equal(&paired, "/job_id", json!(evidence.job_id))?;
    equal(
        &paired,
        "/original_state_sha256",
        json!(evidence.state.sha256),
    )?;
    equal(
        &paired,
        "/validated_at_unix_ms",
        json!(evidence.validated_at_unix_ms),
    )?;
    if decision == Decision::Failed
        && paired.get("failure_stage") == Some(&json!("before_native_switch"))
    {
        return interrupted_install::verify(&state, &paired, evidence, current);
    }
    let old = state
        .get("scheduler_identity")
        .ok_or_else(|| fail("evidence_invalid"))?;
    equal(&paired, "/old_scheduler_identity", old.clone())?;
    let successor = paired
        .get("successor_scheduler_identity")
        .ok_or_else(|| fail("evidence_invalid"))?;
    for key in ["runtime", "canonical"] {
        if old.get(key).is_none() || successor.get(key) != old.get(key) {
            return Err(fail("scheduler_artifact_changed"));
        }
    }
    let old_process = old.get("process").ok_or_else(|| fail("evidence_invalid"))?;
    let new_process = successor
        .get("process")
        .ok_or_else(|| fail("evidence_invalid"))?;
    for key in ["entry", "entry_sha256", "node_binary", "node_sha256"] {
        if old_process.get(key).is_none() || new_process.get(key) != old_process.get(key) {
            return Err(fail("scheduler_artifact_changed"));
        }
    }
    let old_generation = process_from_value(old_process)?;
    let new_generation = process_from_value(new_process)?;
    if old_generation == new_generation && decision == Decision::Candidate {
        if old != successor {
            return Err(fail("retained_scheduler_changed"));
        }
        verify_retained_scheduler(&state, &paired, old, evidence, current)?;
    } else {
        require_dead(&old_generation)?;
    }
    if !process_live(&new_generation)? {
        return Err(fail("successor_not_live"));
    }
    let selector_sha = text_at(&state, "/selector_after_sha256")?;
    let launcher_sha = text_at(&state, "/launcher_after_sha256")?;
    equal(&paired, "/selector_sha256", json!(selector_sha))?;
    equal(&paired, "/launcher_sha256", json!(launcher_sha))?;
    artifact_pin(&FilePin {
        path: selector,
        sha256: selector_sha.into(),
    })?;
    artifact_pin(&FilePin {
        path: launcher,
        sha256: launcher_sha.into(),
    })?;
    // The operator validator preserves and validates the full native/HTTP proofs.
    // Native settlement additionally requires both pinned actual receipts here.
    for key in [
        "native_consumer",
        decision.scheduler_field(),
        "original_state_snapshot",
    ] {
        let pin: FilePin = serde_json::from_value(
            paired
                .get(key)
                .cloned()
                .ok_or_else(|| fail("evidence_invalid"))?,
        )
        .map_err(|_| fail("evidence_invalid"))?;
        let _: Value = json_pin(&pin)?;
        if key == "original_state_snapshot" && pin.sha256 != evidence.state.sha256 {
            return Err(fail("job_state_mismatch"));
        }
    }
    if decision == Decision::Failed {
        verify_failed_details(bridge, mapping, evidence, &state, &paired, guard)?;
    }
    Ok(())
}
