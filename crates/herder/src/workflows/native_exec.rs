//! Workflow adapter for the existing durable process runtime.
//!
//! This module owns no scheduler, process table, or separate journal. A prepared
//! descriptor is safe to put in the workflow journal; process inputs and bounded
//! output stay in the private ExecutionStore. Only the existing worker spawns.

use super::native_policy::NativeExecPolicy;
use crate::{
    auth::identity::{Caller, ConnectionIdentity},
    process::{
        CompletionReason, ExecutionRecord, ExecutionRequest, ExecutionSnapshot, ExecutionState,
        ExecutionStore, StartRequest, UnlaunchedCancellation, execution_ref_for,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::PathBuf, sync::Arc};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecOptions {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub stdin: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecResult {
    pub execution_id: String,
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub cancelled: bool,
    pub truncated: bool,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
}
impl ExecError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            execution_id: None,
        }
    }
    pub fn with_execution_id(mut self, id: impl Into<String>) -> Self {
        self.execution_id = Some(id.into());
        self
    }
}
impl std::fmt::Display for ExecError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for ExecError {}

/// No argv, environment values, stdin or output belong in this descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreparedExec {
    pub execution_id: String,
    pub options_hash: String,
    pub principal: String,
    pub instance: String,
    pub run_id: String,
    pub step_key: String,
    pub policy_generation: String,
    pub timeout_ms: u64,
}

/// The durable journal retains a receipt reference. The bounded result is loaded
/// only for a guest replay and is never serialized into both result and metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecJournal {
    pub options_hash: String,
    #[serde(default)]
    pub resolution_order: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepared: Option<PreparedExec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ExecError>,
    #[serde(skip)]
    pub value: Option<Value>,
}

/// A guest may settle before all processes it started have settled (for example
/// Promise.race, or a rejected Promise.all). Keep its outcome durable while the
/// existing cancellation path proves that no owned process is left behind.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeFinalization {
    pub state: super::JobState,
    pub error: Option<String>,
    pub result: Option<Value>,
    #[serde(default)]
    pub drain_ai: bool,
}

pub(super) fn has_exec_work(job: &super::JobRecord) -> bool {
    !exec_descriptors(job).is_empty()
        || job.result.as_ref().is_some_and(|result| {
            result["pending"].as_array().is_some_and(|pending| {
                pending.iter().any(|call| {
                    call["kind"] == "exec"
                        && call["key"]
                            .as_str()
                            .is_some_and(|key| result["journal"].get(key).is_none())
                })
            })
        })
}

/// Called only after cancellation has confirmed every native tree is complete.
pub(super) fn finish_cancellation(job: &mut super::JobRecord) {
    if job.state != super::JobState::Cancelling {
        return;
    }
    let intent = job
        .metadata
        .as_mut()
        .and_then(Value::as_object_mut)
        .and_then(|metadata| metadata.remove("native_finalization"));
    if let Some(value) = intent {
        let intent = serde_json::from_value::<NativeFinalization>(value.clone());
        let Ok(NativeFinalization {
            state,
            error,
            result,
            ..
        }) = intent
        else {
            job.metadata.as_mut().expect("intent has metadata")["native_finalization"] = value;
            job.status_message =
                Some("native workflow finalization requires reconciliation".into());
            return;
        };
        match state {
            super::JobState::Completed => {
                job.state = state;
                job.progress = 100;
                job.error = None;
                job.result = result;
                job.status_message = Some("workflow completed".into());
                return;
            }
            super::JobState::Failed => {
                job.state = state;
                job.error = error;
                if let Some(result) = result {
                    job.result = Some(result);
                } else if let Some(result) = job.result.as_mut() {
                    result["pending"] = json!([]);
                }
                job.status_message = Some("workflow failed".into());
                return;
            }
            _ => {
                job.metadata.as_mut().expect("intent has metadata")["native_finalization"] = value;
                job.status_message =
                    Some("native workflow finalization requires reconciliation".into());
                return;
            }
        }
    }
    job.state = super::JobState::Cancelled;
    job.status_message = Some("workflow cancelled".into());
}

impl ExecJournal {
    pub fn failed(options_hash: String, error: ExecError) -> Self {
        Self {
            options_hash,
            resolution_order: 0,
            prepared: None,
            error: Some(error),
            value: None,
        }
    }
    pub fn completed(prepared: PreparedExec) -> Self {
        Self {
            options_hash: prepared.options_hash.clone(),
            resolution_order: 0,
            prepared: Some(prepared),
            error: None,
            value: None,
        }
    }
    pub fn guest_response(&self, args: &Value) -> Value {
        let mut response = if self.options_hash != options_hash(args) {
            rejected(ExecError::new(
                "exec_idempotency_conflict",
                "execution parameters changed at an existing workflow step",
            ))
        } else if let Some(error) = &self.error {
            rejected(error.clone())
        } else {
            match &self.value {
                Some(value) => json!({"done":true,"ok":true,"value":value}),
                None => rejected(ExecError::new(
                    "exec_reconcile_required",
                    "saved execution result requires an authorized receipt read",
                )),
            }
        };
        response["resolutionOrder"] = json!(self.resolution_order);
        response
    }
}
fn rejected(error: ExecError) -> Value {
    json!({"done":true,"ok":false,"error":error})
}
pub fn options_hash(args: &Value) -> String {
    hex_digest(&serde_json::to_vec(args).expect("JSON value serializes"))
}
fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
pub fn principal(identity: &ConnectionIdentity) -> Option<&str> {
    match identity.caller() {
        Caller::Principal(principal) => Some(&principal.id.0),
        _ => None,
    }
}

pub type ReplayLoader = Arc<dyn Fn(&ExecJournal) -> Result<Value, ExecError> + Send + Sync>;

pub enum ExecCancellation {
    Pending(Value),
    Stopped(Value),
}

pub enum ExecProgress {
    Pending(Value),
    Completed(ExecResult),
}

pub struct NativeExec {
    store: ExecutionStore,
    worker_binary: PathBuf,
    policy: NativeExecPolicy,
    identity: ConnectionIdentity,
    instance_ref: String,
}
impl NativeExec {
    pub fn new(
        store: ExecutionStore,
        worker_binary: PathBuf,
        policy: NativeExecPolicy,
        identity: ConnectionIdentity,
        instance_ref: String,
    ) -> Self {
        Self {
            store,
            worker_binary,
            policy,
            identity,
            instance_ref,
        }
    }
    pub fn identity(&self) -> &ConnectionIdentity {
        &self.identity
    }
    pub fn instance_ref(&self) -> &str {
        &self.instance_ref
    }
    pub fn policy_generation(&self) -> &str {
        self.policy.generation()
    }

    fn scope(&self, run_id: &str) -> String {
        format!("workflow:{}:{run_id}", self.instance_ref)
    }
    fn verify_principal(&self, owner: &str) -> Result<(), ExecError> {
        if principal(&self.identity) != Some(owner) {
            return Err(ExecError::new(
                "exec_not_authorized",
                "workflow owner identity changed",
            ));
        }
        self.policy.authorize_identity(&self.identity)
    }
    fn verify_descriptor(
        &self,
        owner: &str,
        run_id: &str,
        descriptor: &PreparedExec,
    ) -> Result<(), ExecError> {
        self.verify_principal(owner)?;
        if descriptor.principal != owner
            || descriptor.instance != self.instance_ref
            || descriptor.run_id != run_id
            || descriptor.policy_generation != self.policy.generation()
            || execution_ref_for(owner, &self.scope(run_id), &descriptor.step_key)
                != descriptor.execution_id
        {
            return Err(ExecError::new(
                "exec_not_authorized",
                "execution owner or trusted policy generation changed",
            )
            .with_execution_id(&descriptor.execution_id));
        }
        Ok(())
    }
    fn spec_hash(&self, owner: &str, run_id: &str, step_key: &str, hash: &str) -> String {
        self.spec_hash_for_generation(owner, run_id, step_key, hash, self.policy.generation())
    }
    fn spec_hash_for_generation(&self, owner: &str, run_id: &str, step_key: &str, hash: &str, generation: &str) -> String {
        hex_digest(
            &serde_json::to_vec(&(
                owner,
                &self.instance_ref,
                run_id,
                step_key,
                hash,
                generation,
            ))
            .expect("strings serialize"),
        )
    }
    fn verify_record(
        &self,
        descriptor: &PreparedExec,
        record: &ExecutionRecord,
    ) -> Result<(), ExecError> {
        let valid = record.execution_ref == descriptor.execution_id
            && record.principal_ref == descriptor.principal
            && record.session_ref == self.scope(&descriptor.run_id)
            && record.request_key == descriptor.step_key
            && matches!(&record.request, ExecutionRequest::Start(request) if request.io.as_ref().is_some_and(|options| options.spec_hash == self.spec_hash_for_generation(&descriptor.principal, &descriptor.run_id, &descriptor.step_key, &descriptor.options_hash, &descriptor.policy_generation)));
        if valid {
            Ok(())
        } else {
            Err(ExecError::new(
                "exec_idempotency_conflict",
                "execution receipt does not match this workflow step",
            )
            .with_execution_id(&descriptor.execution_id))
        }
    }

    /// Prepare without spawning. The caller persists a sanitized workflow
    /// suspension before invoking this method, and retains the returned receipt.
    pub fn prepare(
        &self,
        owner: &str,
        run_id: &str,
        step_key: &str,
        args: &Value,
    ) -> Result<PreparedExec, ExecError> {
        self.verify_principal(owner)?;
        let options: ExecOptions = serde_json::from_value(args.clone()).map_err(|_| {
            ExecError::new(
                "exec_invalid_arguments",
                "exec requires valid argv, cwd, stdin, env and numeric limits",
            )
        })?;
        let mut validated = self.policy.authorize(&self.identity, &options)?;
        let options_hash = options_hash(args);
        let execution_id = execution_ref_for(owner, &self.scope(run_id), step_key);
        let descriptor = PreparedExec {
            execution_id: execution_id.clone(),
            options_hash: options_hash.clone(),
            principal: owner.into(),
            instance: self.instance_ref.clone(),
            run_id: run_id.into(),
            step_key: step_key.into(),
            policy_generation: validated.policy_generation,
            timeout_ms: validated.timeout_ms,
        };
        // Absolute deadline belongs to the original durable record, never to a replay.
        match self.store.status(&execution_id) {
            Ok(snapshot) => {
                self.verify_record(&descriptor, &snapshot.record)?;
                return Ok(descriptor);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(unavailable(&execution_id)),
        }
        validated.io.spec_hash = self.spec_hash(owner, run_id, step_key, &options_hash);
        let request = StartRequest {
            scratch: None,
            principal_ref: owner.into(),
            session_ref: self.scope(run_id),
            request_key: step_key.into(),
            argv: validated.argv,
            cwd: validated.cwd,
            deadline_unix_ms: Some(super::unix_ms().saturating_add(validated.timeout_ms)),
            stop_grace_ms: crate::process::default_stop_grace(),
            io: Some(validated.io),
        };
        self.store
            .prepare_start_limited(request, validated.limits)
            .map_err(|error| {
                let code = match error.kind() {
                    io::ErrorKind::WouldBlock => "exec_resource_exhausted",
                    io::ErrorKind::AlreadyExists => "exec_idempotency_conflict",
                    io::ErrorKind::InvalidInput => "exec_invalid_arguments",
                    io::ErrorKind::PermissionDenied => "exec_not_authorized",
                    _ => "exec_reconcile_required",
                };
                ExecError::new(code, "native execution admission could not be completed")
                    .with_execution_id(&execution_id)
            })?;
        Ok(descriptor)
    }

    /// Launch only Prepared executions; all other states are observations of
    /// the original worker. This method never retries a command after Starting.
    pub fn observe_or_start(
        &self,
        owner: &str,
        run_id: &str,
        descriptor: &PreparedExec,
    ) -> Result<ExecProgress, ExecError> {
        self.verify_descriptor(owner, run_id, descriptor)?;
        let mut snapshot = self
            .store
            .status(&descriptor.execution_id)
            .map_err(|_| unavailable(&descriptor.execution_id))?;
        self.verify_record(descriptor, &snapshot.record)?;
        if snapshot.record.state == ExecutionState::Prepared && snapshot.record.receipt.is_none() {
            snapshot = match self
                .store
                .launch_prepared(&descriptor.execution_id, &self.worker_binary)
            {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    return match self.store.try_cancel_unlaunched(&descriptor.execution_id) {
                        Ok(UnlaunchedCancellation::Cancelled(_)) => Err(ExecError::new(
                            "exec_spawn_failed",
                            format!(
                                "native process supervisor launch failed: {}",
                                error.to_string().chars().take(1024).collect::<String>()
                            ),
                        )
                        .with_execution_id(&descriptor.execution_id)),
                        Ok(UnlaunchedCancellation::AlreadyTerminal(snapshot)) => {
                            self.progress(descriptor, snapshot)
                        }
                        _ => Err(unavailable(&descriptor.execution_id)),
                    };
                }
            };
        } else if !snapshot.worker_lock_held && snapshot.record.receipt.is_none() {
            snapshot = self
                .store
                .reconcile(&descriptor.execution_id)
                .map_err(|_| unavailable(&descriptor.execution_id))?;
        }
        self.progress(descriptor, snapshot)
    }

    pub fn result(
        &self,
        owner: &str,
        run_id: &str,
        descriptor: &PreparedExec,
    ) -> Result<ExecResult, ExecError> {
        self.verify_descriptor(owner, run_id, descriptor)?;
        let snapshot = self
            .store
            .status(&descriptor.execution_id)
            .map_err(|_| unavailable(&descriptor.execution_id))?;
        self.verify_record(descriptor, &snapshot.record)?;
        match self.progress(descriptor, snapshot)? {
            ExecProgress::Completed(result) => Ok(result),
            ExecProgress::Pending(_) => Err(unavailable(&descriptor.execution_id)),
        }
    }

    pub fn status(
        &self,
        owner: &str,
        run_id: &str,
        descriptor: &PreparedExec,
    ) -> Result<Value, ExecError> {
        self.verify_descriptor(owner, run_id, descriptor)?;
        let snapshot = self
            .store
            .status(&descriptor.execution_id)
            .map_err(|_| unavailable(&descriptor.execution_id))?;
        self.verify_record(descriptor, &snapshot.record)?;
        Ok(status_value(descriptor, &snapshot.record, super::unix_ms()))
    }

    /// Recover the prepare -> workflow-snapshot crash window using the exact
    /// existing runtime key. This is an observation, never an execution start.
    fn recover_descriptor(
        &self,
        owner: &str,
        run_id: &str,
        step_key: &str,
        options_hash: &str,
        generation: &str,
    ) -> Result<Option<PreparedExec>, ExecError> {
        self.verify_stop_owner(owner)?;
        let execution_id = execution_ref_for(owner, &self.scope(run_id), step_key);
        let snapshot = match self.store.status(&execution_id) {
            Ok(snapshot) => snapshot,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(unavailable(&execution_id)),
        };
        let descriptor = PreparedExec {
            execution_id,
            options_hash: options_hash.into(),
            principal: owner.into(),
            instance: self.instance_ref.clone(),
            run_id: run_id.into(),
            step_key: step_key.into(),
            policy_generation: generation.into(),
            // Only cancellation diagnostics use this reconstructed duration;
            // the authoritative absolute deadline remains in the process record.
            timeout_ms: snapshot
                .record
                .request
                .deadline()
                .unwrap_or(snapshot.record.created_at_unix_ms)
                .saturating_sub(snapshot.record.created_at_unix_ms),
        };
        self.verify_record(&descriptor, &snapshot.record)?;
        Ok(Some(descriptor))
    }

    pub fn cancel(
        &self,
        owner: &str,
        run_id: &str,
        descriptor: &PreparedExec,
    ) -> Result<ExecCancellation, ExecError> {
        self.verify_descriptor(owner, run_id, descriptor)?;
        self.cancel_accepted(owner, run_id, descriptor)
    }

    // This narrow capability is used only for a durable Cancelling job. It
    // cannot launch or return output and does not restore a revoked grant.
    fn verify_stop_owner(&self, owner: &str) -> Result<(), ExecError> {
        if principal(&self.identity) != Some(owner) {
            return Err(ExecError::new("exec_not_authorized", "execution owner changed"));
        }
        self.policy.authorize_bound_identity(&self.identity)
    }

    fn cancel_accepted(&self, owner: &str, run_id: &str, descriptor: &PreparedExec) -> Result<ExecCancellation, ExecError> {
        self.verify_stop_owner(owner)?;
        if descriptor.principal != owner || descriptor.instance != self.instance_ref
            || descriptor.run_id != run_id
            || execution_ref_for(owner, &self.scope(run_id), &descriptor.step_key) != descriptor.execution_id
        {
            return Err(ExecError::new("exec_not_authorized", "execution stop identity changed"));
        }
        let original = self
            .store
            .status(&descriptor.execution_id)
            .map_err(|_| unavailable(&descriptor.execution_id))?;
        self.verify_record(descriptor, &original.record)?;
        let snapshot = match self
            .store
            .try_cancel_unlaunched(&descriptor.execution_id)
            .map_err(|_| unavailable(&descriptor.execution_id))?
        {
            UnlaunchedCancellation::Cancelled(snapshot)
            | UnlaunchedCancellation::AlreadyTerminal(snapshot) => snapshot,
            UnlaunchedCancellation::NotProven(_) => {
                let reconciled = if !original.worker_lock_held && original.record.receipt.is_none() {
                    self.store.reconcile(&descriptor.execution_id)
                } else {
                    Ok(original)
                }.map_err(|_| unavailable(&descriptor.execution_id))?;
                if reconciled.record.receipt.is_some() {
                    reconciled
                } else {
                    self.store.cancel(&descriptor.execution_id)
                        .map_err(|_| unavailable(&descriptor.execution_id))?
                }
            }
        };
        let status = status_value(descriptor, &snapshot.record, super::unix_ms());
        if snapshot
            .record
            .receipt
            .as_ref()
            .is_some_and(|receipt| receipt.tree_complete && !receipt.process_may_be_running)
        {
            Ok(ExecCancellation::Stopped(status))
        } else if snapshot.record.state == ExecutionState::Unknown
            || (snapshot.record.state != ExecutionState::Prepared && !snapshot.worker_lock_held)
        {
            Err(unavailable(&descriptor.execution_id))
        } else {
            Ok(ExecCancellation::Pending(status))
        }
    }

    fn progress(
        &self,
        descriptor: &PreparedExec,
        snapshot: ExecutionSnapshot,
    ) -> Result<ExecProgress, ExecError> {
        let record = &snapshot.record;
        if let Some(receipt) = &record.receipt {
            if !receipt.tree_complete
                || receipt.process_may_be_running
                || receipt.reason == CompletionReason::ObservationLost
            {
                return Err(unavailable(&descriptor.execution_id));
            }
            match receipt.reason {
                CompletionReason::LaunchFailed => {
                    return Err(ExecError::new(
                        "exec_spawn_failed",
                        receipt
                            .detail
                            .as_deref()
                            .unwrap_or("program could not be started")
                            .chars()
                            .take(1024)
                            .collect::<String>(),
                    )
                    .with_execution_id(&descriptor.execution_id));
                }
                CompletionReason::LeaseLost => {
                    return Err(ExecError::new(
                        "exec_not_authorized",
                        "execution authority was lost before completion",
                    )
                    .with_execution_id(&descriptor.execution_id));
                }
                _ => {}
            }
            let output = self
                .store
                .read_output(&descriptor.execution_id)
                .map_err(|_| unavailable(&descriptor.execution_id))?;
            return Ok(ExecProgress::Completed(ExecResult {
                execution_id: descriptor.execution_id.clone(),
                exit_code: receipt.exit_code,
                signal: receipt.signal.map(signal_name),
                stdout: output.stdout,
                stderr: output.stderr,
                duration_ms: receipt.finished_at_unix_ms.saturating_sub(
                    receipt
                        .started_at_unix_ms
                        .unwrap_or(record.created_at_unix_ms),
                ),
                timed_out: receipt.reason == CompletionReason::TimedOut,
                cancelled: receipt.reason == CompletionReason::Cancelled,
                truncated: output.stats.truncated,
                stdout_bytes: output.stats.stdout_bytes,
                stderr_bytes: output.stats.stderr_bytes,
            }));
        }
        if record.state == ExecutionState::Unknown
            || (record.state != ExecutionState::Prepared && !snapshot.worker_lock_held)
        {
            return Err(unavailable(&descriptor.execution_id));
        }
        Ok(ExecProgress::Pending(status_value(descriptor, record, super::unix_ms())))
    }
}

fn unavailable(id: &str) -> ExecError {
    ExecError::new(
        "exec_reconcile_required",
        "the original execution outcome cannot be confirmed; the command was not restarted",
    )
    .with_execution_id(id)
}
fn signal_name(signal: i32) -> String {
    match signal {
        libc::SIGTERM => "SIGTERM".into(),
        libc::SIGKILL => "SIGKILL".into(),
        libc::SIGINT => "SIGINT".into(),
        libc::SIGPIPE => "SIGPIPE".into(),
        libc::SIGSEGV => "SIGSEGV".into(),
        libc::SIGABRT => "SIGABRT".into(),
        _ => format!("SIG{signal}"),
    }
}
fn status_value(descriptor: &PreparedExec, record: &ExecutionRecord, now_ms: u64) -> Value {
    let state = match record.receipt.as_ref().map(|receipt| receipt.reason) {
        Some(CompletionReason::Exited) => "completed",
        Some(CompletionReason::Cancelled) => "cancelled",
        Some(CompletionReason::TimedOut) => "timed_out",
        Some(CompletionReason::LaunchFailed | CompletionReason::LeaseLost
            | CompletionReason::StorageDenied | CompletionReason::StoragePressure) => "failed",
        Some(CompletionReason::ObservationLost) => "reconcile_required",
        None => match record.state {
            ExecutionState::Prepared => "prepared",
            ExecutionState::Starting => "starting",
            ExecutionState::Running => "running",
            ExecutionState::Finished => "completed",
            ExecutionState::Unknown => "reconcile_required",
        },
    };
    let stats = record
        .receipt
        .as_ref()
        .and_then(|receipt| receipt.io_result.as_ref())
        .or(record.io_progress.as_ref());
    let started_at = record
        .started_at_unix_ms
        .and_then(|time| i64::try_from(time).ok())
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|time| time.to_rfc3339());
    json!({"kind":"exec","executionId":descriptor.execution_id,"state":state,
        "startedAt":started_at,"elapsedMs":elapsed_ms(record.started_at_unix_ms, record.receipt.as_ref().map(|receipt| receipt.finished_at_unix_ms), now_ms),
        "timeoutMs":descriptor.timeout_ms,"stdoutBytes":stats.map_or(0, |stats| stats.stdout_bytes),"stderrBytes":stats.map_or(0, |stats| stats.stderr_bytes),
        "outputError":stats.and_then(|stats| stats.capture_error.as_deref())})
}

fn elapsed_ms(started: Option<u64>, finished: Option<u64>, now: u64) -> u64 {
    started.map(|start| finished.unwrap_or(now).saturating_sub(start)).unwrap_or(0)
}

fn cancellation_receipt(descriptor: PreparedExec, status: &Value) -> ExecJournal {
    let mut receipt = ExecJournal::completed(descriptor);
    if status["state"] == "reconcile_required" || status["outputError"].is_string() {
        receipt.error = Some(unavailable(&receipt.prepared.as_ref().expect("prepared receipt").execution_id));
    }
    receipt
}

impl super::WorkflowApplication {
    fn exec_stop_owner_for(&self, job: &super::JobRecord) -> Result<String, ExecError> {
        let executor = self.native_exec.as_ref().ok_or_else(|| ExecError::new("exec_not_authorized", "native executor unavailable"))?;
        let metadata = job.metadata.as_ref().ok_or_else(|| ExecError::new("exec_not_authorized", "execution owner unavailable"))?;
        let owner = metadata["owner_principal"].as_str().ok_or_else(|| ExecError::new("exec_not_authorized", "execution owner unavailable"))?;
        if job.state != super::JobState::Cancelling
            || metadata["owner_instance_id"].as_str() != Some(executor.instance_ref())
            || self.owner_instance() != Some(executor.instance_ref())
        {
            return Err(ExecError::new("exec_not_authorized", "durable stop owner mismatch"));
        }
        executor.verify_stop_owner(owner)?;
        Ok(owner.into())
    }

    pub(super) fn exec_owner_for(&self, job: &super::JobRecord) -> Result<String, ExecError> {
        let owner = job
            .metadata
            .as_ref()
            .and_then(|metadata| metadata["owner_principal"].as_str())
            .ok_or_else(|| {
                ExecError::new(
                    "exec_not_authorized",
                    "workflow has no durable owner identity",
                )
            })?;
        let executor = self.native_exec.as_ref().ok_or_else(|| {
            ExecError::new(
                "exec_not_authorized",
                "native execution is not enabled for this owner",
            )
        })?;
        if self.owner_instance() != Some(executor.instance_ref())
            || job
                .metadata
                .as_ref()
                .and_then(|metadata| metadata["native_exec_policy"].as_str())
                != Some(executor.policy_generation())
        {
            return Err(ExecError::new(
                "exec_not_authorized",
                "workflow owner or trusted policy generation changed",
            ));
        }
        executor.verify_principal(owner)?;
        Ok(owner.into())
    }

    pub(super) fn authorize_exec_job(&self, job: &super::JobRecord) -> Result<(), ExecError> {
        if job
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata["native_exec_policy"].is_string())
        {
            self.exec_owner_for(job)?;
        }
        Ok(())
    }

    pub(super) fn authorize_native_run(&self) -> Result<(), ExecError> {
        if let Some(executor) = &self.native_exec {
            executor.policy.authorize_identity(executor.identity())?;
        }
        Ok(())
    }

    pub(super) fn exec_result_loader(&self, id: &str) -> ReplayLoader {
        let executor = self.native_exec.clone();
        let metadata = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .unwrap_or(Value::Null);
        let owner = metadata["owner_principal"].as_str().map(str::to_owned);
        let instance = metadata["owner_instance_id"].as_str().map(str::to_owned);
        let generation = metadata["native_exec_policy"].as_str().map(str::to_owned);
        let run_id = id.to_owned();
        Arc::new(move |saved: &ExecJournal| {
            let executor = executor.as_ref().ok_or_else(|| {
                ExecError::new(
                    "exec_not_authorized",
                    "native execution is not enabled for this owner",
                )
            })?;
            let owner = owner.as_deref().ok_or_else(|| {
                ExecError::new(
                    "exec_not_authorized",
                    "workflow has no durable owner identity",
                )
            })?;
            if instance.as_deref() != Some(executor.instance_ref())
                || generation.as_deref() != Some(executor.policy_generation())
            {
                return Err(ExecError::new(
                    "exec_not_authorized",
                    "workflow owner or trusted policy generation changed",
                ));
            }
            let descriptor = saved.prepared.as_ref().ok_or_else(|| {
                ExecError::new(
                    "exec_reconcile_required",
                    "missing native completion receipt reference",
                )
            })?;
            executor.verify_descriptor(owner, &run_id, descriptor)?;
            // Launch/configuration errors are immutable journal outcomes. A
            // cleanup cancellation receipt must not reinterpret a failed spawn.
            if let Some(error) = &saved.error {
                return Err(error.clone());
            }
            executor
                .result(owner, &run_id, descriptor)
                .map(|result| serde_json::to_value(result).expect("execution result serializes"))
        })
    }

    /// Called only after a sanitized pending snapshot is durable. Admission is
    /// serialized with workflow_cancel by the existing registry lock.
    pub(super) fn prepare_exec_calls(&self, id: &str, source: &str, calls: &[super::PendingCall]) {
        let mut answered = false;
        for call in calls.iter().filter(|call| call.kind == "exec") {
            let hash = options_hash(&call.args);
            let _ = self.jobs.update(id, |job| {
                if job.state != super::JobState::Waiting {
                    return;
                }
                let authority = self.exec_owner_for(job);
                let Some(result) = job.result.as_mut() else {
                    return;
                };
                if !result["pending"].as_array().is_some_and(|pending| {
                    pending
                        .iter()
                        .any(|entry| entry["key"] == call.key && entry["kind"] == "exec")
                }) || result["journal"].get(&call.key).is_some()
                {
                    return;
                }
                let expected = result["pending"]
                    .as_array()
                    .and_then(|pending| pending.iter().find(|entry| entry["key"] == call.key))
                    .and_then(|entry| entry["args"]["optionsHash"].as_str());
                let prepared = if expected != Some(hash.as_str()) {
                    Err(ExecError::new(
                        "exec_idempotency_conflict",
                        "execution parameters changed before admission",
                    ))
                } else {
                    authority.and_then(|owner| {
                        self.native_exec
                            .as_ref()
                            .expect("authorized executor")
                            .prepare(&owner, id, &call.key, &call.args)
                    })
                };
                match prepared {
                    Ok(prepared) => {
                        result["dispatch"][&call.key] =
                            json!({"nativeExec":prepared,"kind":"exec","state":"prepared"});
                    }
                    Err(error) if error.code == "exec_resource_exhausted" => {
                        result["dispatch"][&call.key] =
                            json!({"kind":"exec","state":"queued","optionsHash":hash});
                    }
                    Err(error) => {
                        record_exec_answer(
                            result,
                            &call.key,
                            ExecJournal::failed(hash.clone(), error),
                        );
                        answered = true;
                    }
                }
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                metadata["native_exec_protocol"] = json!(1);
                metadata["dispatch"] = result["dispatch"].clone();
                metadata["journal"] = result["journal"].clone();
            });
        }
        if answered {
            self.resume_after_exec(id, source);
        }
    }

    fn resume_after_exec(&self, id: &str, source: &str) -> bool {
        let Some(job) = self.jobs.get(id).ok().flatten() else {
            return false;
        };
        if job.state != super::JobState::Waiting {
            return false;
        }
        let Some(result) = job.result else {
            return false;
        };
        let Ok(journal) = serde_json::from_value(result["journal"].clone()) else {
            return false;
        };
        self.spawn_advance(id.into(), source.into(), journal);
        true
    }

    /// Every outstanding position is visited before continuing the guest. The
    /// process workers run concurrently; this tick does not wait for them.
    pub(super) fn drive_exec_calls(
        &self,
        id: &str,
        source: &str,
        calls: &[super::PendingCall],
    ) -> ExecTick {
        let mut answered = false;
        let mut queued = false;
        for call in calls.iter().filter(|call| call.kind == "exec") {
            let _ = self.jobs.update(id, |job| {
                if job.state != super::JobState::Waiting {
                    return;
                }
                let authority = self.exec_owner_for(job);
                let Some(result) = job.result.as_mut() else {
                    return;
                };
                if result["journal"].get(&call.key).is_some() {
                    answered = true;
                    return;
                }
                let Ok(descriptor) = serde_json::from_value::<PreparedExec>(
                    result["dispatch"][&call.key]["nativeExec"].clone(),
                ) else {
                    // Raw arguments are regenerated by deterministic replay;
                    // they are never retained in the waiting snapshot.
                    queued = true;
                    return;
                };
                let observed = authority.and_then(|owner| {
                    self.native_exec
                        .as_ref()
                        .expect("authorized executor")
                        .observe_or_start(&owner, id, &descriptor)
                });
                match observed {
                    Ok(ExecProgress::Pending(status)) => {
                        result["dispatch"][&call.key]["status"] = status
                    }
                    Ok(ExecProgress::Completed(_)) => {
                        record_exec_answer(result, &call.key, ExecJournal::completed(descriptor));
                        answered = true;
                    }
                    Err(error) => {
                        let mut saved = ExecJournal::completed(descriptor);
                        saved.error = Some(error);
                        record_exec_answer(result, &call.key, saved);
                        answered = true;
                    }
                }
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                metadata["dispatch"] = result["dispatch"].clone();
                metadata["journal"] = result["journal"].clone();
            });
        }
        let action = exec_tick_action(answered, queued);
        if action == ExecTick::Answered {
            self.resume_after_exec(id, source);
        }
        action
    }

    /// Admission-only replay must not invalidate an admitted host operation's
    /// Waiting-state checkpoint (in particular a poll's schema correction).
    /// Hold the existing inflight gate through the claim.
    pub(super) fn retry_exec_admission(&self, id: &str) {
        let inflight = self
            .inflight
            .lock()
            .expect("workflow dispatch state is not poisoned");
        self.retry_exec_admission_locked(id, &inflight);
    }

    /// The last finite host operation gives queued native work another chance
    /// before the next periodic tick can arm another poll.
    pub(super) fn finish_host_operation(&self, key: &str) {
        let mut inflight = self
            .inflight
            .lock()
            .expect("workflow dispatch state is not poisoned");
        if let Some(id) = inflight.remove(key) {
            self.retry_exec_admission_locked(&id, &inflight);
        }
    }

    fn retry_exec_admission_locked(&self, id: &str, inflight: &BTreeMap<String, String>) {
        if host_operation_blocks_native_admission(inflight, id) {
            return;
        }
        let Some(job) = self.jobs.get(id).ok().flatten() else {
            return;
        };
        if job.state != super::JobState::Waiting {
            return;
        }
        let Some(result) = job.result else {
            return;
        };
        if !has_queued_native_admission(&result) {
            return;
        }
        if let Some(source) = result["source"].as_str() {
            self.resume_after_exec(id, source);
        }
    }

    pub(super) fn validate_resume_outputs(&self, job: &super::JobRecord) -> Result<(), &'static str> {
        let descriptors = exec_descriptors(job);
        if descriptors.is_empty() { return Ok(()); }
        let executor = self.native_exec.as_ref().ok_or("exec_not_authorized")?;
        for descriptor in descriptors {
            let snapshot = executor.store.status(&descriptor.execution_id)
                .map_err(|_| "exec_reconcile_required")?;
            if snapshot.record.receipt.is_some()
                && executor.store.read_output(&descriptor.execution_id).is_err()
            {
                return Err("exec_reconcile_required");
            }
        }
        Ok(())
    }

    pub(super) fn exec_status(&self, job: &super::JobRecord) -> Vec<Value> {
        let owner = self.exec_owner_for(job);
        exec_descriptors(job).into_iter().map(|descriptor| {
            owner.as_ref().map_err(Clone::clone).and_then(|owner| self.native_exec.as_ref().expect("authorized executor").status(owner, &job.id, &descriptor))
                .unwrap_or_else(|error| json!({"kind":"exec","executionId":descriptor.execution_id,"state":"reconcile_required","error":error}))
        }).collect()
    }

    /// False means termination remains unconfirmed. Keep Cancelling durable and
    /// let the existing tick reconcile; never report success from a signal send.
    pub(super) fn cancel_exec_calls(&self, job: &super::JobRecord) -> bool {
        let owner = self.exec_stop_owner_for(job);
        let mut descriptors: BTreeMap<String, PreparedExec> = exec_descriptors(job)
            .into_iter()
            .map(|descriptor| (descriptor.step_key.clone(), descriptor))
            .collect();
        let pending = job
            .result
            .as_ref()
            .and_then(|result| result["pending"].as_array());
        for call in pending
            .into_iter()
            .flatten()
            .filter(|call| call["kind"] == "exec")
        {
            let Some(key) = call["key"].as_str() else {
                return false;
            };
            if descriptors.contains_key(key) {
                continue;
            }
            let Some(hash) = call["args"]["optionsHash"].as_str() else {
                return false;
            };
            let recovered = owner.as_ref().map_err(Clone::clone).and_then(|owner| {
                self.native_exec
                    .as_ref()
                    .expect("authorized executor")
                    .recover_descriptor(owner, &job.id, key, hash,
                        job.metadata.as_ref().and_then(|meta| meta["native_exec_policy"].as_str()).unwrap_or_default())
            });
            match recovered {
                Ok(Some(descriptor)) => {
                    descriptors.insert(key.into(), descriptor);
                }
                Ok(None) => (),
                Err(error)
                    if self.native_exec.is_none()
                        && error.code == "exec_not_authorized"
                        && !job
                            .metadata
                            .as_ref()
                            .is_some_and(|metadata| metadata["native_exec_policy"].is_string()) => {
                }
                Err(_) => return false,
            }
        }
        let mut complete = true;
        for descriptor in descriptors.into_values() {
            let outcome = owner.as_ref().map_err(Clone::clone).and_then(|owner| {
                self.native_exec
                    .as_ref()
                    .expect("authorized executor")
                    .cancel_accepted(owner, &job.id, &descriptor)
            });
            if !matches!(outcome, Ok(ExecCancellation::Stopped(_))) {
                complete = false;
            }
            let saved = self.jobs.update(&job.id, |job| {
                if job.state != super::JobState::Cancelling { return; }
                let Some(result) = job.result.as_mut() else { return; };
                result["dispatch"][&descriptor.step_key]["nativeExec"] = json!(descriptor);
                match &outcome {
                    Ok(ExecCancellation::Stopped(status)) => {
                        record_exec_answer(result, &descriptor.step_key, cancellation_receipt(descriptor.clone(), status));
                        result["dispatch"][&descriptor.step_key]["status"] = status.clone();
                    }
                    Ok(ExecCancellation::Pending(status)) => {
                        result["dispatch"][&descriptor.step_key]["status"] = status.clone();
                    }
                    Err(error) => {
                        result["dispatch"][&descriptor.step_key]["status"] = json!({"kind":"exec","executionId":descriptor.execution_id,"state":"reconcile_required","error":error});
                        job.status_message = Some("native process cancellation requires reconciliation".into());
                    }
                }
                if let Some(metadata) = &mut job.metadata {
                    metadata["journal"] = result["journal"].clone();
                    metadata["dispatch"] = result["dispatch"].clone();
                }
            });
            if saved.is_err() {
                complete = false;
            }
        }
        complete
    }
}

fn exec_descriptors(job: &super::JobRecord) -> Vec<PreparedExec> {
    (if job.state.terminal() { job.metadata.as_ref() } else { job.result.as_ref() })
        .and_then(|result| result.get("dispatch"))
        .or_else(|| {
            job.metadata
                .as_ref()
                .and_then(|metadata| metadata.get("dispatch"))
        })
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|dispatch| dispatch.values())
        .filter_map(|dispatch| serde_json::from_value(dispatch["nativeExec"].clone()).ok())
        .collect()
}

/// A completed sibling is replayed first; admission-only replay is deferred
/// until the other independent waits have had their scheduling pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExecTick {
    Answered,
    RetryAdmission,
    Idle,
}

fn exec_tick_action(answered: bool, queued: bool) -> ExecTick {
    match (answered, queued) {
        (true, _) => ExecTick::Answered,
        (false, true) => ExecTick::RetryAdmission,
        (false, false) => ExecTick::Idle,
    }
}

// Long-lived resource subscriptions are passive waits: they reconnect after
// replay and must not prevent an independent native command from running.
fn host_operation_blocks_native_admission(inflight: &BTreeMap<String, String>, id: &str) -> bool {
    inflight.iter().any(|(key, owner)| owner == id && !key.starts_with("resource:"))
}

fn has_queued_native_admission(result: &Value) -> bool {
    result["pending"].as_array().is_some_and(|calls| calls.iter().any(|call| {
        call["kind"] == "exec" && call["key"].as_str().is_some_and(|key| {
            result["journal"].get(key).is_none()
                && serde_json::from_value::<PreparedExec>(
                    result["dispatch"][key]["nativeExec"].clone()
                ).is_err()
        })
    }))
}

// Called under the existing JobRegistry mutation lock. Resolution order is
// durable before any guest continuation runs, including simultaneous completions.
fn record_exec_answer(result: &mut Value, key: &str, mut answer: ExecJournal) {
    if result["journal"].get(key).is_some() {
        return;
    }
    let Ok(mut journal) = serde_json::from_value::<super::Journal>(result["journal"].clone())
    else {
        return;
    };
    answer.resolution_order = journal.values()
        .filter_map(super::JournalValue::native_receipt)
        .map(|entry| entry.resolution_order)
        .max()
        .map_or(0, |order| order.saturating_add(1));
    let issued_rev = result["pending"].as_array()
        .and_then(|pending| pending.iter().find(|call| call["key"] == key))
        .and_then(|call| call["issued_rev"].as_u64()).unwrap_or(0);
    let call = super::PendingCall {
        key: key.into(), kind: "exec".into(), args: Value::Null, issued_rev,
    };
    super::stamp_journal(&mut journal, &call, super::JournalValue::Exec {
        native_exec: answer, rev: 0, issued_rev: 0,
    });
    if result["stable_exec_order"] == true {
        super::sequence_journal(&mut journal);
    }
    result["journal"] = json!(journal);
}

#[cfg(test)]
mod native_main_integration_tests {
    use super::*;

    #[test]
    fn native_admission_gate_uses_operation_owner_not_key_prefix() {
        for (key, owner, expected) in [
            ("run:0:agent.ask", "run", true),
            ("poll:run:0:agent.ask", "run", true),
            ("receipt:run:0:agent.ask", "run", true),
            ("deepseek:run:0:agent.ask", "run", true),
            ("poll:other:0:agent.ask", "other", false),
            ("resource:run:0:wait", "run", false),
            ("run:misleading-prefix", "other", false),
        ] {
            let operations = BTreeMap::from([(key.to_owned(), owner.to_owned())]);
            assert_eq!(host_operation_blocks_native_admission(&operations, "run"), expected);
        }
        let queued = json!({
            "pending":[{"key":"0:exec","kind":"exec"},{"key":"1:agent.ask","kind":"agent.ask"}],
            "dispatch":{"1:agent.ask":{"queued_for_slot":true}},"journal":{}
        });
        assert!(has_queued_native_admission(&queued));
        let mut settled = queued.clone();
        settled["journal"]["0:exec"] = json!({"ok":true,"value":null});
        assert!(!has_queued_native_admission(&settled));
    }

    #[test]
    fn native_tick_prioritizes_answers_and_defers_admission_only_replay() {
        for (answered, queued, expected) in [
            (true, true, ExecTick::Answered),
            (true, false, ExecTick::Answered),
            (false, true, ExecTick::RetryAdmission),
            (false, false, ExecTick::Idle),
        ] {
            assert_eq!(exec_tick_action(answered, queued), expected);
        }
    }

    #[test]
    fn native_status_elapsed_uses_observed_time_and_keeps_completion_fixed() {
        for (start, finish, now, expected) in [(None,None,100,0),(Some(20),None,100,80),
            (Some(20),Some(50),100,30),(Some(200),None,100,0)] {
            assert_eq!(elapsed_ms(start,finish,now),expected);
        }
    }

    #[test]
    fn native_cancel_empty_tree_with_unknown_outcome_blocks_resume() {
        let descriptor: PreparedExec=serde_json::from_value(json!({"executionId":"exec-id","optionsHash":"a",
            "principal":"alice","instance":"instance","runId":"run","stepKey":"0:exec","policyGeneration":"generation","timeoutMs":100})).unwrap();
        for (state, expected) in [("cancelled",None),("reconcile_required",Some("exec_reconcile_required"))] {
            let receipt=cancellation_receipt(descriptor.clone(),&json!({"state":state}));
            assert_eq!(receipt.error.as_ref().map(|error| error.code.as_str()),expected);
            let journal=super::super::Journal::from([("0:exec".into(),super::super::JournalValue::Exec {native_exec:receipt,rev:1,issued_rev:0})]);
            assert_eq!(super::super::native_resume_journal(&journal,true,false,&[]).err(),expected);
        }
    }

    #[test]
    fn native_main_integration_receipt_is_stamped_with_its_original_issue_revision() {
        let mut result = json!({
            "stable_exec_order":true,
            "pending":[{"key":"1:exec","kind":"exec","args":{"optionsHash":"synthetic"},"issued_rev":3}],
            "journal":{"0:log":{"ok":true,"value":null,"rev":5,"issued_rev":2}}
        });
        let answer: ExecJournal = serde_json::from_value(json!({"optionsHash":"synthetic"})).unwrap();
        record_exec_answer(&mut result, "1:exec", answer);
        let journal: super::super::Journal = serde_json::from_value(result["journal"].clone()).unwrap();
        assert_eq!(journal["1:exec"].revision(), 6);
        assert_eq!(journal["1:exec"].issued_revision(), 3);
        let saved = result.clone();
        record_exec_answer(&mut result, "1:exec", serde_json::from_value(json!({"optionsHash":"synthetic"})).unwrap());
        assert_eq!(result, saved, "reading the same completion must not stamp it a second time");
    }
}
