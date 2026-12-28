use super::*;

pub(super) fn restart_service() -> Result<SystemctlResult> {
    let environment = bus_environment()?;
    let mut child = match Command::new(SYSTEMCTL)
        .args(["--user", "restart", UNIT])
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            return Ok(SystemctlResult {
                spawned: false,
                exit_code: None,
                signal: None,
                timed_out: false,
                stdout_sha256: hex(&Sha256::digest([])),
                stderr_sha256: hex(&Sha256::digest([])),
                stdout_bytes: 0,
                stderr_bytes: 0,
                error_code: Some("systemctl_spawn_failed".into()),
            });
        }
    };
    let out = child.stdout.take().ok_or_else(invalid)?;
    let err = child.stderr.take().ok_or_else(invalid)?;
    let stdout = thread::spawn(move || output_digest(out));
    let stderr = thread::spawn(move || output_digest(err));
    let deadline = Instant::now() + Duration::from_secs(COMMAND_SECONDS);
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                timed_out = true;
                let _ = child.kill();
                break child
                    .wait()
                    .map_err(|_| fail("repair_child_state_unknown"))?;
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail("repair_child_state_unknown"));
            }
        }
    };
    let (stdout_sha256, stdout_bytes) = stdout
        .join()
        .map_err(|_| fail("repair_output_unavailable"))?
        .map_err(unavailable)?;
    let (stderr_sha256, stderr_bytes) = stderr
        .join()
        .map_err(|_| fail("repair_output_unavailable"))?
        .map_err(unavailable)?;
    Ok(SystemctlResult {
        spawned: true,
        exit_code: status.code(),
        signal: status.signal(),
        timed_out,
        stdout_sha256,
        stderr_sha256,
        stdout_bytes,
        stderr_bytes,
        error_code: timed_out.then(|| "systemctl_deadline_outcome_unknown".into()),
    })
}
pub(super) fn acknowledgement(
    intent: &RepairIntent,
    intent_pin: &FilePin,
    receipt: Option<&FilePin>,
    attempted: bool,
) -> Value {
    let mut value = json!({"repairId":intent.repair_id,"requestKey":intent.request_key,"jobId":intent.job_id,
        "evidenceSha256":intent.evidence.sha256,"intentPath":intent_pin.path,"intentSha256":intent_pin.sha256,
        "status":if receipt.is_some(){"recorded"}else{"unknown"},"restartAttempted":attempted,
        "bindingResolved":false,"requiresReconciliation":true});
    if let Some(pin) = receipt {
        value["receiptPath"] = json!(pin.path);
        value["receiptSha256"] = json!(pin.sha256);
    }
    value
}
