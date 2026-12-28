//! Verification of failed HTTP and failed-detail evidence.
use super::*;

pub(super) fn verify_failed_http(evidence: &Evidence, paired: &Value) -> Result<()> {
    equal(paired, "/operational_readiness", json!(false))?;
    let failure = pinned_value(paired, "/scheduler_failure")?;
    for (key, value) in [
        ("/version", json!(1)),
        ("/kind", json!("herder-canonical-runtime-failure-v1")),
        ("/outcome", json!("failed")),
        ("/operational_readiness", json!(false)),
        ("/job_id", json!(evidence.job_id)),
        ("/http_status", json!(503)),
        ("/http_body_complete", json!(true)),
        ("/authenticated_request", json!(true)),
        ("/response/error", json!("canonical_runtime_unavailable")),
        (
            "/request/endpoint",
            json!("http://127.0.0.1:18787/api/canonical-runtime-status"),
        ),
    ] {
        equal(&failure, key, value)?;
    }
    bounded_id(&failure, "/provider_operation_id")?;
    bounded_id(&failure, "/request/challenge")?;
    bounded_id(&failure, "/request/probe/harness")?;
    bounded_id(&failure, "/request/probe/native_session_id")?;
    if failure.pointer("/request/probe/node_ref").is_some() {
        bounded_id(&failure, "/request/probe/node_ref")?;
    }
    let successor = paired
        .get("successor_scheduler_identity")
        .ok_or_else(invalid)?;
    equal(&failure, "/before", successor.clone())?;
    equal(&failure, "/after", successor.clone())?;
    let observed = unsigned_at(&failure, "/observed_at_unix_ms")?;
    let started = unsigned_at(&failure, "/started_at_unix_ms")?;
    let now = now_ms()?;
    if started > observed || observed > now + 5000 || now.saturating_sub(observed) > 60000 {
        return Err(fail("failure_evidence_invalid_or_stale"));
    }
    let body_pin = value_pin(&failure, "/body")?;
    equal(&failure, "/http_body_sha256", json!(body_pin.sha256))?;
    let body: Value = json_pin(&body_pin)?;
    equal(&failure, "/response", body)?;
    // Full provider provenance is validated by the pinned Python operator. Native
    // settlement also requires the immutable raw provider and observation bytes.
    let _: Value = pinned_value(&failure, "/provider_result")?;
    let observation = pinned_value(&failure, "/observation")?;
    equal(&observation, "/version", json!(1))?;
    equal(
        &observation,
        "/kind",
        json!("herder-canonical-http-observation"),
    )?;
    for key in [
        "request",
        "before",
        "after",
        "body",
        "response",
        "http_status",
        "http_body_complete",
        "http_body_sha256",
        "started_at_unix_ms",
        "observed_at_unix_ms",
        "request_receipt",
        "reconciliation_plan",
    ] {
        equal(
            &observation,
            &format!("/{key}"),
            failure.get(key).cloned().ok_or_else(invalid)?,
        )?;
    }
    let request_receipt = pinned_value(&failure, "/request_receipt")?;
    equal(&request_receipt, "/version", json!(1))?;
    equal(
        &request_receipt,
        "/kind",
        json!("herder-reconciliation-http-request"),
    )?;
    equal(&request_receipt, "/request", failure["request"].clone())?;
    equal(&request_receipt, "/before", successor.clone())?;
    equal(
        &request_receipt,
        "/plan",
        failure["reconciliation_plan"].clone(),
    )?;
    if unsigned_at(&request_receipt, "/created_at_unix_ms")? > started {
        return Err(fail("failure_request_mismatch"));
    }
    let plan_pin = value_pin(&failure, "/reconciliation_plan")?;
    if plan_pin != value_pin(paired, "/plan")? {
        return Err(fail("failure_request_mismatch"));
    }
    let plan: Value = json_pin(&plan_pin)?;
    equal(&plan, "/version", json!(1))?;
    equal(
        &plan,
        "/kind",
        json!("herder-canonical-rollout-reconciliation-plan-v1"),
    )?;
    equal(&plan, "/job_id", json!(evidence.job_id))?;
    equal(&plan, "/challenge", failure["request"]["challenge"].clone())?;
    equal(&plan, "/successor_scheduler_identity", successor.clone())?;
    let _: Value = pinned_value(paired, "/failed_plan")?;
    Ok(())
}
pub(super) fn verify_failed_details(
    bridge: &Bridge,
    mapping: &ProjectMapping,
    evidence: &Evidence,
    state: &Value,
    paired: &Value,
    guard: &GuardEvidence,
) -> Result<()> {
    verify_failed_http(evidence, paired)?;
    let effects = pinned_value(paired, "/effect_completion")?;
    for (key, value) in [
        ("/version", json!(1)),
        (
            "/kind",
            json!("herder-controlled-rollout-effects-terminal-v1"),
        ),
        ("/job_id", json!(evidence.job_id)),
        ("/complete", json!(true)),
    ] {
        equal(&effects, key, value)?;
    }
    let original = value_pin(&effects, "/original_state_snapshot")?;
    if original.sha256 != evidence.state.sha256 {
        return Err(fail("job_state_mismatch"));
    }
    let original_state: Value = json_pin(&original)?;
    if &original_state != state {
        return Err(fail("job_state_mismatch"));
    }
    // All effects need durable terminal evidence. Loss of a remote task archive
    // does not erase a source-pinned local driver that reaped the installer.
    for pointer in [
        "/install/receipt",
        "/install/plan",
        "/install/recipe",
        "/install/driver",
        "/install/intent",
        "/install/start_intent",
        "/native_restart/binding",
        "/native_restart/provider_result",
        "/coordinator/provider_result",
        "/coordinator/driver",
    ] {
        let _: Value = pinned_value(&effects, pointer)?;
    }
    file_bytes(
        &value_pin(&effects, "/install/driver_source")?,
        true,
        MAX_FILE,
    )?;
    bounded_id(&effects, "/coordinator/provider_operation_id")?;
    let install = pinned_value(&effects, "/install/receipt")?;
    equal(&install, "/version", json!(1))?;
    equal(&install, "/kind", json!("canonical-ts-installed"))?;
    equal(
        &install,
        "/state",
        json!("started_pending_paired_readiness"),
    )?;
    let old = state.get("scheduler_identity").ok_or_else(invalid)?;
    for (to, from) in [
        ("/source_commit", "/runtime/source_commit"),
        ("/pid", "/process/pid"),
        ("/start_ticks", "/process/start_ticks"),
        ("/entry", "/process/entry"),
        ("/node_binary", "/process/node_binary"),
    ] {
        equal(
            &install,
            to,
            old.pointer(from).cloned().ok_or_else(invalid)?,
        )?;
    }
    equal(
        &install,
        "/plan_sha256",
        json!(value_pin(&effects, "/install/plan")?.sha256),
    )?;
    let driver = pinned_value(&effects, "/install/driver")?;
    equal(&driver, "/returncode", json!(0))?;
    let stdout: Value = serde_json::from_str(text_at(&driver, "/stdout")?)
        .map_err(|_| fail("effect_completion_invalid"))?;
    equal(&stdout, "/status", json!("installed_listener_ready"))?;
    for key in ["source_commit", "pid", "start_ticks"] {
        equal(
            &stdout,
            &format!("/{key}"),
            install.get(key).cloned().ok_or_else(invalid)?,
        )?;
    }
    let coordinator = pinned_value(&effects, "/coordinator/driver")?;
    equal(&coordinator, "/phase", json!("unknown"))?;
    equal(&coordinator, "/returncode", json!(1))?;
    equal(&coordinator, "/state", json!(evidence.state.path))?;
    equal(&coordinator, "/state_sha256", json!(evidence.state.sha256))?;
    verify_terminal_repair(bridge, mapping, evidence, state, &effects, guard)
}
