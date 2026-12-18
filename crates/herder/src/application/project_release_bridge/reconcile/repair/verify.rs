use super::*;

pub(super) fn pin_bytes(path: &Path) -> Result<FilePin> {
    let bytes = fs::read(path).map_err(unavailable)?;
    let pin = FilePin {
        path: path.into(),
        sha256: hex(&Sha256::digest(&bytes)),
    };
    let _: Value = json_pin(&pin)?;
    Ok(pin)
}
pub(super) fn public_artifact(pin: &FilePin, root_only: bool) -> Result<()> {
    if !valid_hash(&pin.sha256) {
        return Err(invalid());
    }
    canonical_path(&pin.path).map_err(unavailable)?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&pin.path)
        .map_err(unavailable)?;
    let before = file.metadata().map_err(unavailable)?;
    let uid = unsafe { libc::geteuid() };
    if !before.is_file()
        || before.nlink() != 1
        || before.mode() & 0o022 != 0
        || if root_only {
            before.uid() != 0
        } else {
            before.uid() != 0 && before.uid() != uid
        }
    {
        return Err(fail("repair_artifact_untrusted"));
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let n = file.read(&mut buffer).map_err(unavailable)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    let after = file.metadata().map_err(unavailable)?;
    let named = fs::symlink_metadata(&pin.path).map_err(unavailable)?;
    let stable = |m: &fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mode(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    if stable(&before) != stable(&after)
        || stable(&after) != stable(&named)
        || hex(&hasher.finalize()) != pin.sha256
    {
        return Err(fail("repair_artifact_changed"));
    }
    Ok(())
}
pub(super) fn plan_pin(plan: &Value, key: &str) -> Result<FilePin> {
    serde_json::from_value(
        plan.get(key)
            .cloned()
            .ok_or_else(|| fail("repair_plan_invalid"))?,
    )
    .map_err(|_| fail("repair_plan_invalid"))
}
pub(super) fn current_process(plan: &Value) -> Result<ProcessIdentity> {
    process_from_value(
        plan.pointer("/old_scheduler_identity/process")
            .ok_or_else(|| fail("repair_plan_invalid"))?,
    )
}
pub(super) fn verify_repair_plan(
    e: &RepairEvidence,
    request: &ReconcileRequest,
    bridge: &Bridge,
) -> Result<Value> {
    let now = now_ms()?;
    if e.version != 1
        || e.kind != "herder-project-release-ts-repair-v1"
        || e.request_key.is_empty()
        || e.request_key.len() > 256
        || e.request_key.chars().any(char::is_control)
        || e.validated_at_unix_ms > now + 5000
        || now.saturating_sub(e.validated_at_unix_ms) > 60000
    {
        return Err(fail("repair_evidence_invalid_or_stale"));
    }
    if e.state.path != e.job_dir.join("state.json") {
        return Err(fail("job_state_mismatch"));
    }
    let state: Value = json_pin(&e.state)?;
    for (key, value) in [
        ("/job_id", json!(e.job_id)),
        ("/job_dir", json!(e.job_dir)),
        ("/phase", json!("unknown")),
        ("/coordinator", json!(e.coordinator)),
        ("/release_identity/project", json!(request.proof.project)),
        ("/release_identity/owner", json!(request.proof.owner)),
        ("/release_identity/fence", json!(request.proof.fence)),
        ("/deployment_target", json!(request.proof.deployment_target)),
        ("/release_state", json!(bridge.config.ledger)),
    ] {
        equal(&state, key, value)?;
    }
    if state.get("canonical_reconciliation").is_some() {
        return Err(fail("repair_already_settled"));
    }
    let selector = PathBuf::from(text_at(&state, "/selector")?);
    let launcher = PathBuf::from(text_at(&state, "/launcher")?);
    let occupancy_path = selector.parent().ok_or_else(invalid)?.join(format!(
        ".{}.process-leases-rollout.json",
        selector
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(invalid)?
    ));
    if e.occupancy.path != occupancy_path {
        return Err(fail("occupancy_mismatch"));
    }
    let occupancy: Value = json_pin(&e.occupancy)?;
    for (key, value) in [
        ("/job_id", json!(e.job_id)),
        ("/job_dir", json!(e.job_dir)),
        ("/phase", json!("active")),
        ("/selector", json!(selector)),
    ] {
        equal(&occupancy, key, value)?;
    }
    let plan: Value = json_pin(&e.repair_plan)?;
    for (key, value) in [
        ("/version", json!(1)),
        ("/kind", json!("herder-canonical-ts-repair-plan-v1")),
        ("/operation", json!("restart_ts")),
        ("/job_id", json!(e.job_id)),
        ("/request_key", json!(e.request_key)),
    ] {
        equal(&plan, key, value)?;
    }
    let original: Value = json_pin(&plan_pin(&plan, "original_plan")?)?;
    equal(&original, "/state", json!(e.state))?;
    equal(&original, "/job_id", json!(e.job_id))?;
    equal(
        &original,
        "/original_state_snapshot/sha256",
        json!(e.state.sha256),
    )?;
    let old = state.get("scheduler_identity").ok_or_else(invalid)?;
    let actual = plan.get("old_scheduler_identity").ok_or_else(invalid)?;
    for key in ["runtime", "canonical"] {
        if old.get(key).is_none() || old.get(key) != actual.get(key) {
            return Err(fail("scheduler_artifact_changed"));
        }
    }
    for key in ["entry", "entry_sha256", "node_binary", "node_sha256"] {
        if old["process"].get(key).is_none()
            || old["process"].get(key) != actual["process"].get(key)
        {
            return Err(fail("scheduler_artifact_changed"));
        }
    }
    equal(&plan, "/old_scheduler_identity/service/unit", json!(UNIT))?;
    let selector_sha = text_at(&state, "/selector_after_sha256")?;
    let launcher_sha = text_at(&state, "/launcher_after_sha256")?;
    equal(&plan, "/selector_sha256", json!(selector_sha))?;
    equal(&plan, "/launcher_sha256", json!(launcher_sha))?;
    artifact_pin(&FilePin {
        path: selector,
        sha256: selector_sha.into(),
    })?;
    artifact_pin(&FilePin {
        path: launcher,
        sha256: launcher_sha.into(),
    })?;
    let systemctl = plan_pin(&plan, "systemctl")?;
    if systemctl.path != Path::new(SYSTEMCTL) {
        return Err(fail("repair_command_invalid"));
    }
    public_artifact(&systemctl, true)?;
    Ok(plan)
}
pub(super) fn verify_live(
    bridge: &Bridge,
    mapping: &ProjectMapping,
    request: &ReconcileRequest,
    context: &Evidence,
    guard: &GuardEvidence,
    lock: &TargetExecutionLock,
) -> Result<()> {
    verify_original(bridge, mapping, request, context, guard)?;
    require_dead(&context.coordinator)?;
    let live = lock
        .verify_owned_claim(
            &bridge.authority,
            AUTH,
            &guard.claim_id,
            &guard.principal_ref,
            guard.revision,
        )
        .map_err(claim_error)?;
    let expires = live.expires_at.as_deref().ok_or_else(proof_error)?;
    let expires = claim::parse_expiry_seconds(expires).map_err(unavailable)?;
    // The lease must cover the complete bounded restart observation.
    if expires
        <= claim::now_seconds()
            .map_err(unavailable)?
            .saturating_add(COMMAND_SECONDS + 5)
    {
        return Err(fail("repair_lease_window_insufficient"));
    }
    let binding = claim::read_execution_binding(&bridge.authority, &mapping.resource_ref, AUTH)
        .map_err(unavailable)?
        .ok_or_else(proof_error)?;
    if binding.resolved_receipt.is_some() {
        return Err(fail("repair_already_settled"));
    }
    expected_file(
        &bridge.resource_dir(mapping)?.join("execution-binding.json"),
        &context.binding_sha256,
    )
}
