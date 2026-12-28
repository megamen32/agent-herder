//! Public reconcile entry points: operator pin, response and serve loop.
use super::*;

pub(super) fn operator_pin() -> Result<FilePin> {
    let path = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(unavailable)?;
    let mut file = File::open(&path).map_err(unavailable)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let len = file.read(&mut buffer).map_err(unavailable)?;
        if len == 0 {
            break;
        }
        digest.update(&buffer[..len]);
    }
    Ok(FilePin {
        path,
        sha256: hex(&digest.finalize()),
    })
}
pub(super) fn response(
    path: &Path,
    receipt: &ReconciliationReceipt,
    bytes: &[u8],
    decision: Decision,
) -> Value {
    let sha = hex(&Sha256::digest(bytes));
    let mut value = json!({"finished":true,"reconciled":true,"guardId":receipt.guard.guard_id,
        "receiptRef":format!("{}:{}:{sha}",receipt.guard.execution_ref,decision.reference()),
        "receiptPath":path,"receiptSha256":sha,"evidenceSha256":receipt.evidence.sha256,"jobId":receipt.job_id});
    if decision == Decision::Failed {
        value["outcome"] = json!("failed");
        value["operationalReadiness"] = json!(false);
    }
    value
}
pub fn reconcile(config_path: &Path, request: ReconcileRequest) -> Result<Value> {
    if request.version != 1 {
        return Err(invalid());
    }
    let decision = Decision::from_action(&request.action)?;
    let evidence: Evidence = json_pin(&request.evidence)?;
    if evidence.outcome != decision.outcome() {
        return Err(invalid());
    }
    artifact_pin(&evidence.sealed_bridge)?;
    // This separate operator authenticates the pinned sealed bridge as provenance.
    // Bridge::open still accepts only its own registered executable.
    let bridge = Bridge::open_registered(config_path, &evidence.sealed_bridge.path)?;
    verify_sealed_files(config_path, &bridge, &evidence)?;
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
    let guard: GuardEvidence = json_pin(&evidence.guard_intent)?;
    require_dead(&evidence.coordinator)?;
    // No new HeldGuard, execution reference, ownership generation, or effects.
    let _lock = TargetExecutionLock::try_acquire(&bridge.authority, &mapping.resource_ref, AUTH)
        .map_err(claim_error)?;
    verify_original(&bridge, &mapping, &request, &evidence, &guard)?;
    let directory = bridge.resource_dir(&mapping)?.join("compat-guards");
    let path = directory.join(format!("{}.{}", guard.guard_id, decision.suffix()));
    let ordinary = directory.join(format!("{}.receipt.json", guard.guard_id));
    let opposite = directory.join(format!(
        "{}.{}",
        guard.guard_id,
        decision.opposite().suffix()
    ));
    if receipt_present(&ordinary)? || receipt_present(&opposite)? {
        return Err(fail("different_terminal_receipt"));
    }
    let binding = claim::read_execution_binding(&bridge.authority, &mapping.resource_ref, AUTH)
        .map_err(unavailable)?
        .ok_or_else(proof_error)?;
    let receipt = match read_private::<ReconciliationReceipt>(&path, true) {
        Ok(existing) => {
            if existing.version != 1
                || existing.kind != decision.receipt_kind()
                || existing.outcome != decision.outcome()
                || existing.guard != guard
                || existing.evidence != request.evidence
                || existing.paired_proof != evidence.paired_proof
                || existing.job_id != evidence.job_id
                || existing.original_binding_sha256 != evidence.binding_sha256
            {
                return Err(fail("reconciliation_conflict"));
            }
            existing
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if binding.resolved_receipt.is_some() {
                return Err(fail("different_terminal_receipt"));
            }
            if decision == Decision::Failed {
                verify_live_decision(&bridge, &guard, &_lock)?;
            }
            expected_file(
                &bridge
                    .resource_dir(&mapping)?
                    .join("execution-binding.json"),
                &evidence.binding_sha256,
            )?;
            verify_decision(&evidence, &request, &bridge, &mapping, &guard, decision)?;
            verify_sealed_files(config_path, &bridge, &evidence)?;
            verify_original(&bridge, &mapping, &request, &evidence, &guard)?;
            // Repeat exact mutable evidence and liveness immediately before journaling.
            verify_decision(&evidence, &request, &bridge, &mapping, &guard, decision)?;
            let receipt = ReconciliationReceipt {
                version: 1,
                kind: decision.receipt_kind().into(),
                outcome: decision.outcome().into(),
                job_id: evidence.job_id.clone(),
                guard: guard.clone(),
                evidence: request.evidence.clone(),
                paired_proof: evidence.paired_proof.clone(),
                original_binding_sha256: evidence.binding_sha256.clone(),
                operator: operator_pin()?,
                reconciled_at_unix_ms: now_ms()?,
            };
            verify_original(&bridge, &mapping, &request, &evidence, &guard)?;
            require_dead(&evidence.coordinator)?;
            if now_ms()?.saturating_sub(evidence.validated_at_unix_ms) > 60000 {
                return Err(fail("candidate_evidence_invalid_or_stale"));
            }
            if decision == Decision::Failed {
                verify_live_decision(&bridge, &guard, &_lock)?;
            }
            atomic_json(&path, &receipt).map_err(unavailable)?;
            receipt
        }
        Err(_) => return Err(fail("reconciliation_receipt_invalid")),
    };
    let bytes = fs::read(&path).map_err(unavailable)?;
    let reply = response(&path, &receipt, &bytes, decision);
    let receipt_ref = reply["receiptRef"].as_str().ok_or_else(invalid)?;
    if binding
        .resolved_receipt
        .as_deref()
        .is_some_and(|r| r != receipt_ref)
    {
        return Err(fail("different_terminal_receipt"));
    }
    verify_original(&bridge, &mapping, &request, &evidence, &guard)?;
    require_dead(&evidence.coordinator)?;
    claim::clear_execution_binding(
        &bridge.authority,
        &mapping.resource_ref,
        AUTH,
        &guard.claim_id,
        &guard.principal_ref,
        &guard.execution_ref,
        receipt_ref,
    )
    .map_err(claim_error)?;
    Ok(reply)
}
pub fn serve_once(
    config_path: &Path,
    mut input: impl Read,
    mut output: impl Write,
) -> io::Result<bool> {
    let mut bytes = Vec::new();
    input
        .by_ref()
        .take((MAX_LINE + 1) as u64)
        .read_to_end(&mut bytes)?;
    let result = if bytes.len() > MAX_LINE {
        Err(invalid())
    } else {
        serde_json::from_slice::<ReconcileRequest>(&bytes)
            .map_err(|_| invalid())
            .and_then(|request| reconcile(config_path, request))
    };
    let success = result.is_ok();
    write_envelope(&mut output, result)?;
    Ok(success)
}
