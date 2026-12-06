//! Verify that the original scheduler and native pair survived a pre-switch failure.
use super::*;

pub(super) fn verify(state: &Value, paired: &Value, evidence: &Evidence, now: u64) -> Result<()> {
    equal(state, "/error_type", json!("FileExistsError"))?;
    equal(state, "/recovery_evidence/outcome", json!("baseline"))?;
    for key in [
        "install_receipt",
        "awaiting_restart_at_unix_ms",
        "native_drain",
    ] {
        if state.get(key).is_some() {
            return Err(fail("native_switch_already_started"));
        }
    }
    let backup = Path::new(text_at(state, "/backup")?);
    canonical_directory(backup).map_err(unavailable)?;
    if fs::read_dir(backup).map_err(unavailable)?.next().is_some() {
        return Err(fail("backup_has_install_artifacts"));
    }
    for key in ["selector", "launcher"] {
        artifact_pin(&FilePin {
            path: text_at(state, &format!("/{key}"))?.into(),
            sha256: text_at(state, &format!("/{key}_before_sha256"))?.into(),
        })?;
    }
    let baseline = state.get("baseline_runtime").ok_or_else(invalid)?;
    equal(state, "/recovery_evidence/runtime", baseline.clone())?;
    for key in ["core", "compat"] {
        if !process_live(&process_from_value(baseline.get(key).ok_or_else(invalid)?)?)? {
            return Err(fail("baseline_runtime_changed"));
        }
    }
    let scheduler = state.get("scheduler_identity").ok_or_else(invalid)?;
    equal(
        state,
        "/recovery_evidence/scheduler/identity",
        scheduler.clone(),
    )?;
    if !process_live(&process_from_value(
        scheduler.get("process").ok_or_else(invalid)?,
    )?)? {
        return Err(fail("baseline_scheduler_changed"));
    }
    for (field, hash_field) in [
        ("native_consumer", "consumer_receipt_sha256"),
        ("scheduler_preflight", "scheduler_proof_sha256"),
    ] {
        let pin = value_pin(paired, &format!("/{field}"))?;
        equal(
            state,
            &format!("/recovery_evidence/{hash_field}"),
            json!(pin.sha256),
        )?;
        let receipt: Value = json_pin(&pin)?;
        let observed = unsigned_at(&receipt, "/observed_at_unix_ms")?;
        if observed > now + 5000 || now.saturating_sub(observed) > 60000 {
            return Err(fail("baseline_observation_stale"));
        }
        bounded_id(&receipt, "/provider_operation_id")?;
        let challenge = state.get("challenge").ok_or_else(invalid)?;
        if field == "native_consumer" {
            equal(&receipt, "/job_id", json!(evidence.job_id))?;
            equal(&receipt, "/method", json!("mcp_tools"))?;
            equal(&receipt, "/challenge", challenge.clone())?;
            equal(&receipt, "/ref", json!("AgentHerder"))?;
        } else {
            equal(&receipt, "/stage", json!("preflight"))?;
            equal(&receipt, "/request/challenge", challenge.clone())?;
            equal(&receipt, "/response/challenge", challenge.clone())?;
            for key in ["runtime", "process", "canonical"] {
                equal(
                    &receipt,
                    &format!("/response/{key}"),
                    scheduler.get(key).ok_or_else(invalid)?.clone(),
                )?;
            }
        }
    }
    Ok(())
}
