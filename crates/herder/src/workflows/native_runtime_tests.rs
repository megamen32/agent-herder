use super::*;
use crate::process::{CompletionReceipt, ExecutionObservation};

pub(in crate::workflows::native_exec) fn receipt(reason: CompletionReason) -> CompletionReceipt {
    CompletionReceipt {
        execution_ref: "id".into(),
        node_ref: "node".into(),
        reason,
        started_at_unix_ms: None,
        finished_at_unix_ms: 10,
        exit_code: None,
        signal: None,
        descendant_failure: false,
        tree_complete: true,
        process_may_be_running: false,
        evidence_source: "test".into(),
        stdout_path: Default::default(),
        stderr_path: Default::default(),
        detail: None,
        io_result: None,
    }
}

fn snapshot() -> ExecutionSnapshot {
    let request = StartRequest {
        principal_ref: "owner".into(),
        session_ref: "session".into(),
        request_key: "key".into(),
        argv: vec!["cmd".into()],
        cwd: ".".into(),
        deadline_unix_ms: None,
        stop_grace_ms: 0,
        scratch: None,
        io: None,
    };
    let record = ExecutionRecord {
        schema_version: 1,
        execution_ref: "id".into(),
        node_ref: "node".into(),
        principal_ref: "owner".into(),
        session_ref: "session".into(),
        request_key: "key".into(),
        payload_hash: "hash".into(),
        request: ExecutionRequest::Start(request),
        state: ExecutionState::Prepared,
        created_at_unix_ms: 0,
        started_at_unix_ms: None,
        heartbeat_at_unix_ms: None,
        worker: None,
        tree_scope: None,
        process: None,
        observed_members: vec![],
        root_exit: None,
        receipt: None,
        finalization_pending: false,
        finalization_error: None,
        observation_detail: None,
        io_progress: None,
    };
    ExecutionSnapshot {
        record,
        observation: ExecutionObservation::Pending,
        confirmed_live: false,
        worker_lock_held: false,
        scratch: None,
    }
}

#[test]
fn status_preserves_observation_loss_and_cancellation() {
    let descriptor = PreparedExec {
        execution_id: "id".into(),
        options_hash: "hash".into(),
        principal: "owner".into(),
        instance: "instance".into(),
        run_id: "run".into(),
        step_key: "key".into(),
        policy_generation: "generation".into(),
        timeout_ms: 1,
    };
    for (reason, expected) in [
        (CompletionReason::ObservationLost, "reconcile_required"),
        (CompletionReason::Cancelled, "cancelled"),
    ] {
        let mut record = snapshot().record;
        record.receipt = Some(receipt(reason));
        assert_eq!(status_value(&descriptor, &record, 20)["state"], expected);
    }
}

#[test]
fn observation_and_launch_failure_decisions() {
    for (state, receipt, lock, expected) in [
        (
            ExecutionState::Prepared,
            false,
            false,
            ObserveAction::Launch,
        ),
        (
            ExecutionState::Running,
            false,
            false,
            ObserveAction::Reconcile,
        ),
        (
            ExecutionState::Running,
            false,
            true,
            ObserveAction::Progress,
        ),
        (
            ExecutionState::Prepared,
            true,
            false,
            ObserveAction::Progress,
        ),
    ] {
        assert_eq!(observe_action(state, receipt, lock), expected);
    }
    for (result, expected) in [
        (
            Ok(UnlaunchedCancellation::Cancelled(snapshot())),
            LaunchFailure::SpawnFailed,
        ),
        (
            Ok(UnlaunchedCancellation::AlreadyTerminal(snapshot())),
            LaunchFailure::Progress,
        ),
        (
            Ok(UnlaunchedCancellation::NotProven(snapshot())),
            LaunchFailure::Unavailable,
        ),
        (Err(io::Error::other("failure")), LaunchFailure::Unavailable),
    ] {
        assert_eq!(launch_failure(&result), expected);
    }
}
