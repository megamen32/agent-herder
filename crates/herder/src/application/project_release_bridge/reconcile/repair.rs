//! One explicit restart of the installed TS service under an abandoned guard.
//! A durable attempt, including one without an ACK, is never dispatched again.
use super::*;
use std::{
    os::unix::{fs::FileTypeExt, process::ExitStatusExt},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

mod apply;
mod observe;
mod restart;
mod verify;
use apply::*;
use observe::*;
use restart::*;
use verify::*;

const SYSTEMCTL: &str = "/usr/bin/systemctl";
const UNIT: &str = "agent-herder.service";
const COMMAND_SECONDS: u64 = 60;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepairEvidence {
    version: u8,
    kind: String,
    request_key: String,
    job_id: String,
    job_dir: PathBuf,
    state: FilePin,
    occupancy: FilePin,
    guard_intent: FilePin,
    binding_sha256: String,
    sealed_bridge: FilePin,
    config_sha256: String,
    ledger_sha256: String,
    process_config_sha256: String,
    coordinator: ProcessIdentity,
    validated_at_unix_ms: u64,
    repair_plan: FilePin,
}
impl RepairEvidence {
    fn context(&self) -> Evidence {
        Evidence {
            version: self.version,
            kind: self.kind.clone(),
            outcome: "repair".into(),
            job_id: self.job_id.clone(),
            job_dir: self.job_dir.clone(),
            state: self.state.clone(),
            occupancy: self.occupancy.clone(),
            guard_intent: self.guard_intent.clone(),
            binding_sha256: self.binding_sha256.clone(),
            sealed_bridge: self.sealed_bridge.clone(),
            config_sha256: self.config_sha256.clone(),
            ledger_sha256: self.ledger_sha256.clone(),
            process_config_sha256: self.process_config_sha256.clone(),
            coordinator: self.coordinator.clone(),
            validated_at_unix_ms: self.validated_at_unix_ms,
            paired_proof: self.repair_plan.clone(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepairIntent {
    version: u8,
    kind: String,
    repair_id: String,
    request_key: String,
    job_id: String,
    guard: GuardEvidence,
    evidence: FilePin,
    repair_plan: FilePin,
    operator: FilePin,
    old_process: ProcessIdentity,
    started_at_unix_ms: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemctlResult {
    pub spawned: bool,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    pub stdout_sha256: String,
    pub stderr_sha256: String,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub error_code: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepairReceipt {
    version: u8,
    kind: String,
    repair_id: String,
    request_key: String,
    job_id: String,
    evidence: FilePin,
    intent: FilePin,
    operator: FilePin,
    systemctl: SystemctlResult,
    started_at_unix_ms: u64,
    finished_at_unix_ms: u64,
    old_process: ProcessIdentity,
}

pub fn repair(config_path: &Path, request: ReconcileRequest) -> Result<Value> {
    repair_with(
        config_path,
        request,
        observe_runtime,
        operator_pin,
        restart_service,
    )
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
            .and_then(|request| repair(config_path, request))
    };
    let ok = result.is_ok();
    write_envelope(&mut output, result)?;
    Ok(ok)
}

#[cfg(test)]
mod tests;
