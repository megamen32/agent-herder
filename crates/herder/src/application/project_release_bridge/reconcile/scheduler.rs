//! Verification of the retained scheduler, sealed files and original guard.
use super::*;

pub(super) fn verify_retained_scheduler(
    state: &Value,
    paired: &Value,
    scheduler: &Value,
    evidence: &Evidence,
    now: u64,
) -> Result<()> {
    equal(state, "/phase", json!("unknown"))?;
    equal(
        state,
        "/scheduler_preflight_evidence/identity",
        scheduler.clone(),
    )?;
    let preflight_pin = value_pin(paired, "/original_scheduler_preflight")?;
    if preflight_pin.path != evidence.job_dir.join("scheduler-preflight.json")
        || preflight_pin.sha256 != text_at(state, "/scheduler_preflight_sha256")?
    {
        return Err(fail("scheduler_preflight_changed"));
    }
    let preflight: Value = json_pin(&preflight_pin)?;
    equal(&preflight, "/stage", json!("preflight"))?;
    let operational = pinned_value(paired, "/scheduler_consumer")?;
    equal(&operational, "/stage", json!("consumer"))?;
    equal(&operational, "/job_id", json!(evidence.job_id))?;
    equal(
        &operational,
        "/response/readiness_scope",
        json!("operational"),
    )?;
    equal(&operational, "/response/migration_ready", json!(true))?;
    equal(
        &operational,
        "/response/probe/decision/complete",
        json!(true),
    )?;
    let challenge = text_at(&operational, "/request/challenge")?;
    if !valid_hash(challenge) {
        return Err(fail("scheduler_proof_changed"));
    }
    equal(&operational, "/response/challenge", json!(challenge))?;
    for (field, pointer) in [
        ("process", "/response/process"),
        ("runtime", "/response/runtime"),
        ("canonical", "/response/canonical"),
    ] {
        let expected = scheduler.get(field).ok_or_else(invalid)?;
        equal(&preflight, pointer, expected.clone())?;
        equal(&operational, pointer, expected.clone())?;
    }
    let observed = unsigned_at(&operational, "/observed_at_unix_ms")?;
    if observed < unsigned_at(state, "/awaiting_restart_at_unix_ms")?
        || observed > now + 5000
        || now.saturating_sub(observed) > 60000
    {
        return Err(fail("scheduler_proof_stale"));
    }
    Ok(())
}

pub(super) fn verify_sealed_files(
    config_path: &Path,
    bridge: &Bridge,
    evidence: &Evidence,
) -> Result<()> {
    expected_file(config_path, &evidence.config_sha256)?;
    expected_file(&bridge.config.ledger, &evidence.ledger_sha256)?;
    expected_file(
        &bridge.config.process_config,
        &evidence.process_config_sha256,
    )?;
    artifact_pin(&evidence.sealed_bridge)
}
pub(super) fn verify_original(
    bridge: &Bridge,
    mapping: &ProjectMapping,
    request: &ReconcileRequest,
    evidence: &Evidence,
    guard: &GuardEvidence,
) -> Result<()> {
    bridge.validate_revision(mapping)?;
    crate::ownership::migration_hold::ensure_clear(&bridge.authority, &mapping.resource_ref, AUTH)
        .map_err(|_| fail("migration_hold"))?;
    let proof_request = BridgeRequest {
        action: BridgeAction::Check,
        project: Some(request.proof.project.clone()),
        owner: Some(request.proof.owner.clone()),
        token: Some(request.proof.token.clone()),
        fence: Some(request.proof.fence),
        deployment_target: Some(request.proof.deployment_target.clone()),
        ttl_seconds: None,
        cleanup: false,
    };
    // An expired generation is historical evidence only. No lease is extended.
    let (current, purpose) = bridge.verify(mapping, &proof_request, false)?;
    if guard.version != 1
        || guard.finished_at_seconds.is_some()
        || guard.resource_ref != mapping.resource_ref
        || guard.claim_id != current.claim_id
        || guard.principal_ref != bridge.config.principal_ref
        || guard.revision != mapping.revision
        || guard.fence != purpose.fence
        || guard.execution_ref != format!("release-{}", guard.guard_id)
        || !guard.guard_id.starts_with("guard-")
        || guard.guard_id.len() != 38
        || !guard.guard_id[6..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(proof_error());
    }
    let expected_intent = bridge
        .resource_dir(mapping)?
        .join("compat-guards")
        .join(format!("{}.intent.json", guard.guard_id));
    if evidence.guard_intent.path != expected_intent {
        return Err(proof_error());
    }
    let actual: GuardEvidence = json_pin(&evidence.guard_intent)?;
    if &actual != guard {
        return Err(proof_error());
    }
    let binding = claim::read_execution_binding(&bridge.authority, &mapping.resource_ref, AUTH)
        .map_err(unavailable)?
        .ok_or_else(proof_error)?;
    if binding.resource_ref != guard.resource_ref
        || binding.claim_id != guard.claim_id
        || binding.principal_ref != guard.principal_ref
        || binding.resource_revision != guard.revision
        || binding.execution_ref != guard.execution_ref
    {
        return Err(proof_error());
    }
    Ok(())
}
