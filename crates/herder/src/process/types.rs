use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartRequest {
    pub principal_ref: String,
    pub session_ref: String,
    pub request_key: String,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    /// Absolute persisted deadline. Restarting a worker never extends it.
    pub deadline_unix_ms: Option<u64>,
    #[serde(default = "default_stop_grace")]
    pub stop_grace_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch: Option<super::scratch::ScratchRequest>,
    /// Explicit native-workflow inputs. Omission preserves old request hashes.
    /// These private execution inputs must never be copied into public diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io: Option<ProcessIoOptions>,
}
pub fn default_stop_grace() -> u64 {
    2_000
}

#[cfg(test)]
mod scratch_compatibility_tests {
    use super::*;

    #[test]
    fn legacy_start_payload_bytes_and_hash_inputs_do_not_change() {
        let legacy = r#"{"mode":"start","request":{"principal_ref":"alice","session_ref":"session","request_key":"key","argv":["/bin/true"],"cwd":"/owned/work","deadline_unix_ms":null,"stop_grace_ms":2000}}"#;
        let request: ExecutionRequest = serde_json::from_str(legacy).unwrap();
        assert_eq!(serde_json::to_string(&request).unwrap(), legacy);
        let public = r#"{"mode":"start","argv":["/bin/true"],"cwd":"/owned/work","deadline_unix_ms":null,"stop_grace_ms":2000}"#;
        let builder: crate::mcp::catalog::ProcessExecution = serde_json::from_str(public).unwrap();
        assert_eq!(serde_json::to_string(&builder).unwrap(), public);
    }

    #[test]
    fn optional_scratch_changes_identity_and_is_rejected_for_attach_and_remote() {
        let plain = serde_json::json!({"mode":"start","argv":["/bin/true"],"cwd":"/owned/work","deadline_unix_ms":null,"stop_grace_ms":2000});
        let mut enrolled = plain.clone();
        enrolled["scratch"] = serde_json::json!({"policy_ref":"owned","peak_bytes":1024});
        let typed: crate::mcp::catalog::ProcessExecution =
            serde_json::from_value(enrolled).unwrap();
        assert_ne!(serde_json::to_value(typed).unwrap(), plain);
        for value in [
            serde_json::json!({"mode":"attach","pid":1,"scratch":{"policy_ref":"owned","peak_bytes":1}}),
            serde_json::json!({"mode":"remote_start","executor_ref":"remote","argv":["/bin/true"],"cwd":"/owned/work","deadline_unix_ms":1,"scratch":{"policy_ref":"owned","peak_bytes":1}}),
        ] {
            assert!(
                serde_json::from_value::<crate::mcp::catalog::ProcessExecution>(value).is_err()
            );
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIoOptions {
    pub stdin: String,
    pub env: BTreeMap<String, String>,
    pub max_output_bytes: u64,
    pub expected_uid: u32,
    pub expected_gid: u32,
    pub isolation: Option<super::isolation::ProcessIsolation>,
    pub spec_hash: String,
    /// Filled by ExecutionStore; stdin and env move to a private input artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_hash: Option<String>,
}

/// Admission counts use the same persistent execution store as process automations.
#[derive(Debug, Clone, Copy)]
pub struct ExecutionLimits {
    pub per_scope: usize,
    pub per_principal: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIoStats {
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub stored_stdout_bytes: u64,
    pub stored_stderr_bytes: u64,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    pub stdout: String,
    pub stderr: String,
    pub stats: ProcessIoStats,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachRequest {
    pub principal_ref: String,
    pub session_ref: String,
    pub request_key: String,
    /// Must be captured on this exact node, never inferred from a command substring.
    pub process: ProcessIdentity,
    pub deadline_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "mode",
    content = "request",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ExecutionRequest {
    Start(StartRequest),
    Attach(AttachRequest),
    RemoteStart(super::remote::RemoteStartRequest),
}
impl ExecutionRequest {
    pub fn principal_ref(&self) -> &str {
        match self {
            Self::Start(v) => &v.principal_ref,
            Self::Attach(v) => &v.principal_ref,
            Self::RemoteStart(v) => &v.principal_ref,
        }
    }
    pub fn session_ref(&self) -> &str {
        match self {
            Self::Start(v) => &v.session_ref,
            Self::Attach(v) => &v.session_ref,
            Self::RemoteStart(v) => &v.session_ref,
        }
    }
    pub fn request_key(&self) -> &str {
        match self {
            Self::Start(v) => &v.request_key,
            Self::Attach(v) => &v.request_key,
            Self::RemoteStart(v) => &v.request_key,
        }
    }
    pub fn deadline(&self) -> Option<u64> {
        match self {
            Self::Start(v) => v.deadline_unix_ms,
            Self::Attach(v) => v.deadline_unix_ms,
            Self::RemoteStart(v) => Some(v.deadline_unix_ms),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    pub node_ref: String,
    pub boot_id: String,
    pub pid: u32,
    /// Kernel birth cookie, scoped to node and boot. Linux uses /proc starttime;
    /// Darwin uses proc_uniqidentifierinfo.p_uniqueid, which survives exec.
    pub start_ticks: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessObservation {
    Alive,
    Gone,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionState {
    Prepared,
    Starting,
    Running,
    Finished,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessExit {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionReason {
    Exited,
    Cancelled,
    TimedOut,
    LaunchFailed,
    LeaseLost,
    ObservationLost,
    StorageDenied,
    StoragePressure,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletionReceipt {
    pub execution_ref: String,
    pub node_ref: String,
    pub reason: CompletionReason,
    pub started_at_unix_ms: Option<u64>,
    pub finished_at_unix_ms: u64,
    /// Exit status of the originally launched command, not a guess from liveness.
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    /// An observed descendant exit failed. Darwin cannot reap orphan exits;
    /// its receipt records the command's real exit and a separate empty-tree proof.
    pub descendant_failure: bool,
    /// True only when a kernel scope or subreaper proves the entire tree stopped.
    pub tree_complete: bool,
    pub process_may_be_running: bool,
    pub evidence_source: String,
    pub stdout_path: PathBuf,
    pub stderr_path: PathBuf,
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_result: Option<ProcessIoStats>,
}
impl CompletionReceipt {
    pub fn succeeded(&self) -> bool {
        self.reason == CompletionReason::Exited
            && self.exit_code == Some(0)
            && self.signal.is_none()
            && self.tree_complete
            && !self.descendant_failure
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionRecord {
    pub schema_version: u32,
    pub execution_ref: String,
    pub node_ref: String,
    pub principal_ref: String,
    pub session_ref: String,
    pub request_key: String,
    pub payload_hash: String,
    pub request: ExecutionRequest,
    pub state: ExecutionState,
    pub created_at_unix_ms: u64,
    pub started_at_unix_ms: Option<u64>,
    pub heartbeat_at_unix_ms: Option<u64>,
    pub worker: Option<ProcessIdentity>,
    #[serde(default)]
    pub tree_scope: Option<ProcessTreeScope>,
    pub process: Option<ProcessIdentity>,
    pub observed_members: Vec<ProcessIdentity>,
    pub root_exit: Option<ProcessExit>,
    pub receipt: Option<CompletionReceipt>,
    pub finalization_pending: bool,
    pub finalization_error: Option<String>,
    pub observation_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_progress: Option<ProcessIoStats>,
}
impl ExecutionRecord {
    /// Controller identity and execution identity are distinct for remote work.
    pub fn executor_node_ref(&self) -> &str {
        match &self.request {
            ExecutionRequest::RemoteStart(r) => &r.executor.node_ref,
            _ => &self.node_ref,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionObservation {
    Pending,
    ConfirmedLive,
    Terminal,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionSnapshot {
    pub record: ExecutionRecord,
    pub observation: ExecutionObservation,
    pub confirmed_live: bool,
    pub worker_lock_held: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch: Option<super::scratch::ScratchStatus>,
}

/// This operation never stops an admitted worker or an attached external process.
#[derive(Debug, Clone)]
pub enum UnlaunchedCancellation {
    Cancelled(ExecutionSnapshot),
    AlreadyTerminal(ExecutionSnapshot),
    NotProven(ExecutionSnapshot),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerBackend {
    Auto,
    Direct,
    SystemdUser,
    LaunchdUser,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProcessTreeScope {
    LinuxCgroup(LinuxCgroupScope),
    DarwinCoalition(DarwinCoalitionScope),
}
/// Keep the original Linux representation readable by existing durable stores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinuxCgroupScope {
    pub cgroup_path: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub boot_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DarwinCoalitionScope {
    pub coalition_id: u64,
    pub boot_id: String,
    pub launchd_domain: String,
    pub launchd_label: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerOutcome {
    Completed,
    AlreadyRunning,
    NoReplayUnknown,
}
