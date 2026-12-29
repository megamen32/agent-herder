use super::native_runtime::{signal_name, status_value};
use super::*;
use crate::process::CompletionReceipt;
#[cfg(test)]
#[path = "native_stop_tests.rs"]
mod tests;

#[derive(Debug, PartialEq, Eq)]
enum ProgressDecision {
    Unavailable,
    SpawnFailed,
    NotAuthorized,
    ReadOutput,
    Pending,
}

fn progress_decision(
    receipt: Option<&CompletionReceipt>,
    state: ExecutionState,
    worker_lock_held: bool,
) -> ProgressDecision {
    if let Some(receipt) = receipt {
        if !receipt.tree_complete
            || receipt.process_may_be_running
            || receipt.reason == CompletionReason::ObservationLost
        {
            ProgressDecision::Unavailable
        } else {
            match receipt.reason {
                CompletionReason::LaunchFailed => ProgressDecision::SpawnFailed,
                CompletionReason::LeaseLost => ProgressDecision::NotAuthorized,
                _ => ProgressDecision::ReadOutput,
            }
        }
    } else if state == ExecutionState::Unknown
        || (state != ExecutionState::Prepared && !worker_lock_held)
    {
        ProgressDecision::Unavailable
    } else {
        ProgressDecision::Pending
    }
}

impl NativeExec {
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
    pub(super) fn verify_stop_owner(&self, owner: &str) -> Result<(), ExecError> {
        if principal(&self.identity) != Some(owner) {
            return Err(ExecError::new(
                "exec_not_authorized",
                "execution owner changed",
            ));
        }
        self.policy.authorize_bound_identity(&self.identity)
    }

    pub(super) fn cancel_accepted(
        &self,
        owner: &str,
        run_id: &str,
        descriptor: &PreparedExec,
    ) -> Result<ExecCancellation, ExecError> {
        self.verify_stop_owner(owner)?;
        if descriptor.principal != owner
            || descriptor.instance != self.instance_ref
            || descriptor.run_id != run_id
            || execution_ref_for(owner, &self.scope(run_id), &descriptor.step_key)
                != descriptor.execution_id
        {
            return Err(ExecError::new(
                "exec_not_authorized",
                "execution stop identity changed",
            ));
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
                let reconciled = if !original.worker_lock_held && original.record.receipt.is_none()
                {
                    self.store.reconcile(&descriptor.execution_id)
                } else {
                    Ok(original)
                }
                .map_err(|_| unavailable(&descriptor.execution_id))?;
                if reconciled.record.receipt.is_some() {
                    reconciled
                } else {
                    self.store
                        .cancel(&descriptor.execution_id)
                        .map_err(|_| unavailable(&descriptor.execution_id))?
                }
            }
        };
        let status = status_value(descriptor, &snapshot.record, super::super::unix_ms());
        if snapshot
            .record
            .receipt
            .as_ref()
            .is_some_and(|receipt| receipt.tree_complete && !receipt.process_may_be_running)
        {
            Ok(ExecCancellation::Stopped(status))
        } else if snapshot.record.state == ExecutionState::Unknown
            && self.store.lost_tree_gone(&snapshot)
        {
            // Nobody is left to stop. The status stays reconcile_required, so the
            // journal keeps an error for this step and nothing is restarted.
            Ok(ExecCancellation::Stopped(status))
        } else if snapshot.record.state == ExecutionState::Unknown
            || (snapshot.record.state != ExecutionState::Prepared && !snapshot.worker_lock_held)
        {
            Err(unavailable(&descriptor.execution_id))
        } else {
            Ok(ExecCancellation::Pending(status))
        }
    }

    pub(super) fn progress(
        &self,
        descriptor: &PreparedExec,
        snapshot: ExecutionSnapshot,
    ) -> Result<ExecProgress, ExecError> {
        let record = &snapshot.record;
        match progress_decision(
            record.receipt.as_ref(),
            record.state,
            snapshot.worker_lock_held,
        ) {
            ProgressDecision::Unavailable => Err(unavailable(&descriptor.execution_id)),
            ProgressDecision::SpawnFailed => {
                let receipt = record.receipt.as_ref().expect("spawn failure has receipt");
                Err(ExecError::new(
                    "exec_spawn_failed",
                    receipt
                        .detail
                        .as_deref()
                        .unwrap_or("program could not be started")
                        .chars()
                        .take(1024)
                        .collect::<String>(),
                )
                .with_execution_id(&descriptor.execution_id))
            }
            ProgressDecision::NotAuthorized => {
                Err(ExecError::new(
                    "exec_not_authorized",
                    "execution authority was lost before completion",
                )
                .with_execution_id(&descriptor.execution_id))
            }
            ProgressDecision::ReadOutput => {
                let receipt = record.receipt.as_ref().expect("output has receipt");
                let output = self
                    .store
                    .read_output(&descriptor.execution_id)
                    .map_err(|_| unavailable(&descriptor.execution_id))?;
                Ok(ExecProgress::Completed(ExecResult {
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
                }))
            }
            ProgressDecision::Pending => Ok(ExecProgress::Pending(status_value(
                descriptor,
                record,
                super::super::unix_ms(),
            ))),
        }
    }
}
