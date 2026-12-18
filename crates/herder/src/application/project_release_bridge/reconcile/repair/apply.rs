use super::*;

pub(super) fn repair_with(
    config_path: &Path,
    request: ReconcileRequest,
    observe: impl Fn(&Value) -> Result<()>,
    identify_operator: impl FnOnce() -> Result<FilePin>,
    execute: impl FnOnce() -> Result<SystemctlResult>,
) -> Result<Value> {
    if request.version != 1 || request.action != "repair_ts" {
        return Err(invalid());
    }
    if request.proof.deployment_target.unit != UNIT {
        return Err(fail("repair_target_mismatch"));
    }
    let e: RepairEvidence = json_pin(&request.evidence)?;
    let context = e.context();
    let bridge = Bridge::open_registered(config_path, &e.sealed_bridge.path)?;
    verify_sealed_files(config_path, &bridge, &context)?;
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
    let mapping = bridge.mapping(&proof_request)?.clone();
    bridge.validate_target_request(&mapping, Some(&request.proof.deployment_target))?;
    let guard: GuardEvidence = json_pin(&e.guard_intent)?;
    let lock = TargetExecutionLock::try_acquire(&bridge.authority, &mapping.resource_ref, AUTH)
        .map_err(claim_error)?;
    verify_original(&bridge, &mapping, &request, &context, &guard)?;
    require_dead(&e.coordinator)?;
    let directory = bridge.resource_dir(&mapping)?.join("compat-guards");
    let intent_path = directory.join(format!("{}.ts-repair.intent.json", guard.guard_id));
    let receipt_path = directory.join(format!("{}.ts-repair.receipt.json", guard.guard_id));
    match read_private::<RepairIntent>(&intent_path, true) {
        Ok(intent) => {
            if intent.version != 1
                || intent.kind != "herder-project-release-ts-repair-intent-v1"
                || intent.guard != guard
                || intent.evidence != request.evidence
                || intent.repair_plan != e.repair_plan
                || intent.job_id != e.job_id
                || intent.request_key != e.request_key
            {
                return Err(fail("repair_idempotency_conflict"));
            }
            let intent_pin = pin_bytes(&intent_path)?;
            let receipt = match read_private::<RepairReceipt>(&receipt_path, true) {
                Ok(receipt) => {
                    if receipt.version != 1
                        || receipt.kind != "herder-project-release-ts-repair-receipt-v1"
                        || receipt.intent != intent_pin
                        || receipt.evidence != request.evidence
                        || receipt.job_id != e.job_id
                        || receipt.request_key != e.request_key
                        || receipt.repair_id != intent.repair_id
                        || receipt.old_process != intent.old_process
                        || receipt.operator != intent.operator
                    {
                        return Err(fail("repair_receipt_conflict"));
                    }
                    Some(pin_bytes(&receipt_path)?)
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(_) => return Err(fail("repair_receipt_invalid")),
            };
            return Ok(acknowledgement(
                &intent,
                &intent_pin,
                receipt.as_ref(),
                false,
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(_) => return Err(fail("repair_attempt_unreadable")),
    }
    if receipt_path.exists() {
        return Err(fail("repair_receipt_conflict"));
    }
    verify_live(&bridge, &mapping, &request, &context, &guard, &lock)?;
    let plan = verify_repair_plan(&e, &request, &bridge)?;
    observe(&plan)?;
    let operator = identify_operator()?;
    // Last full pinned-plan and live-owner observations precede the durable attempt.
    verify_sealed_files(config_path, &bridge, &context)?;
    verify_repair_plan(&e, &request, &bridge)?;
    observe(&plan)?;
    verify_live(&bridge, &mapping, &request, &context, &guard, &lock)?;
    let intent = RepairIntent {
        version: 1,
        kind: "herder-project-release-ts-repair-intent-v1".into(),
        repair_id: format!("{}:ts-repair", guard.guard_id),
        request_key: e.request_key.clone(),
        job_id: e.job_id.clone(),
        guard: guard.clone(),
        evidence: request.evidence.clone(),
        repair_plan: e.repair_plan.clone(),
        operator: operator.clone(),
        old_process: current_process(&plan)?,
        started_at_unix_ms: now_ms()?,
    };
    atomic_json(&intent_path, &intent).map_err(unavailable)?;
    let intent_pin = pin_bytes(&intent_path)?;
    // Any failure from this point leaves a durable, non-replayable attempt.
    observe(&plan)?;
    public_artifact(&plan_pin(&plan, "systemctl")?, true)?;
    verify_live(&bridge, &mapping, &request, &context, &guard, &lock)?;
    let result = execute()?;
    let receipt = RepairReceipt {
        version: 1,
        kind: "herder-project-release-ts-repair-receipt-v1".into(),
        repair_id: intent.repair_id.clone(),
        request_key: e.request_key,
        job_id: e.job_id,
        evidence: request.evidence,
        intent: intent_pin.clone(),
        operator,
        systemctl: result,
        started_at_unix_ms: intent.started_at_unix_ms,
        finished_at_unix_ms: now_ms()?,
        old_process: intent.old_process.clone(),
    };
    atomic_json(&receipt_path, &receipt).map_err(unavailable)?;
    let receipt_pin = pin_bytes(&receipt_path)?;
    // The original binding, claim and UNKNOWN checkpoint are deliberately unchanged.
    Ok(acknowledgement(
        &intent,
        &intent_pin,
        Some(&receipt_pin),
        true,
    ))
}
