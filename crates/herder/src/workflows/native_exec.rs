//! Workflow adapter for the existing durable process runtime.
//!
//! This module owns no scheduler, process table, or separate journal. A prepared
//! descriptor is safe to put in the workflow journal; process inputs and bounded
//! output stay in the private ExecutionStore. Only the existing worker spawns.

#[path = "native_receipt.rs"]
mod native_receipt;
#[cfg(test)]
#[path = "native_receipt_tests.rs"]
mod native_receipt_tests;

#[path = "native_runtime.rs"]
mod native_runtime;
#[path = "native_stop.rs"]
mod native_stop;
pub use self::native_runtime::NativeExec;
use self::native_runtime::unavailable;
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
use self::native_receipt::hex_digest;
pub use self::native_receipt::{ExecError, ExecJournal, PreparedExec, options_hash};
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
    use super::native_runtime::elapsed_ms;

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
