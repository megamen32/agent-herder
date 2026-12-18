use super::super::native_runtime::tests::receipt;
use super::*;

#[test]
fn progress_decisions_preserve_receipt_outcomes() {
    for (reason, complete, running, expected) in [
        (
            CompletionReason::ObservationLost,
            true,
            false,
            ProgressDecision::Unavailable,
        ),
        (
            CompletionReason::Exited,
            false,
            false,
            ProgressDecision::Unavailable,
        ),
        (
            CompletionReason::Exited,
            true,
            true,
            ProgressDecision::Unavailable,
        ),
        (
            CompletionReason::LaunchFailed,
            true,
            false,
            ProgressDecision::SpawnFailed,
        ),
        (
            CompletionReason::LeaseLost,
            true,
            false,
            ProgressDecision::NotAuthorized,
        ),
        (
            CompletionReason::Cancelled,
            true,
            false,
            ProgressDecision::ReadOutput,
        ),
    ] {
        let mut value = receipt(reason);
        value.tree_complete = complete;
        value.process_may_be_running = running;
        assert_eq!(
            progress_decision(Some(&value), ExecutionState::Finished, false),
            expected
        );
    }
    assert_eq!(
        progress_decision(None, ExecutionState::Unknown, false),
        ProgressDecision::Unavailable
    );
    assert_eq!(
        progress_decision(None, ExecutionState::Prepared, false),
        ProgressDecision::Pending
    );
}
