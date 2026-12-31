//! Workflow adapter for the existing durable process runtime.
//!
//! This module owns no scheduler, process table, or separate journal. A prepared
//! descriptor is safe to put in the workflow journal; process inputs and bounded
//! output stay in the private ExecutionStore. Only the existing worker spawns.

#[path = "native_receipt.rs"]
mod native_receipt;

#[path = "native_runtime.rs"]
mod native_runtime;
#[path = "native_stop.rs"]
mod native_stop;
use self::native_receipt::hex_digest;
pub use self::native_receipt::{ExecError, ExecJournal, PreparedExec, options_hash};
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_cut: Option<ExecOnCut>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExecOnCut {
    Repeat,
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
                retain_terminal_journal(job);
                job.result = result;
                job.status_message = Some("workflow completed".into());
                return;
            }
            super::JobState::Failed => {
                job.state = state;
                job.error = error;
                retain_terminal_journal(job);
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
    retain_terminal_journal(job);
    job.state = super::JobState::Cancelled;
    job.status_message = Some("workflow cancelled".into());
}

/// Older cancelling runs already have a terminal snapshot; do not replace it.
fn retain_terminal_journal(job: &mut super::JobRecord) {
    if let Some(journal) = job.result.as_ref().and_then(|result| result.get("journal")) {
        let metadata = job.metadata.get_or_insert_with(|| json!({}));
        if metadata.get("journal").is_none() {
            metadata["journal"] = journal.clone();
        }
    }
}

pub fn principal(identity: &ConnectionIdentity) -> Option<&str> {
    match identity.caller() {
        Caller::Principal(principal) => Some(&principal.id.0),
        _ => None,
    }
}

pub use super::journal::ReplayLoader;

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
        receipt.error = Some(unavailable(
            &receipt
                .prepared
                .as_ref()
                .expect("prepared receipt")
                .execution_id,
        ));
    }
    receipt
}

mod application;
mod cut;
pub(super) use self::cut::pending_exec_args;
mod tick;
pub(super) use self::tick::ExecTick;
use self::tick::*;
#[cfg(test)]
mod main_integration_tests;
