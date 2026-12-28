use super::*;

/// What one record proves before any launch marker is inspected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnlaunchedRecordProof {
    /// The record cannot prove that the command never had an effect.
    NotProven,
    /// The record already carries an immutable terminal receipt.
    AlreadyTerminal,
    /// The record is a pristine preparation; only the launch markers can still prove use.
    MayBeCancelled,
}

/// What the cancellation attempt achieved under the record gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnlaunchedOutcome {
    NotProven,
    Cancelled,
    AlreadyTerminal,
}

/// Decide what the record alone proves. No lock, file or clock is read here.
pub(crate) fn unlaunched_record_proof(record: &ExecutionRecord) -> UnlaunchedRecordProof {
    if !matches!(record.request, ExecutionRequest::Start(_)) {
        return UnlaunchedRecordProof::NotProven;
    }
    if record.receipt.is_some() {
        return UnlaunchedRecordProof::AlreadyTerminal;
    }
    if record.state != ExecutionState::Prepared
        || record.worker.is_some()
        || record.tree_scope.is_some()
        || record.process.is_some()
        || record.started_at_unix_ms.is_some()
        || record.heartbeat_at_unix_ms.is_some()
        || record.root_exit.is_some()
        || !record.observed_members.is_empty()
    {
        return UnlaunchedRecordProof::NotProven;
    }
    UnlaunchedRecordProof::MayBeCancelled
}

/// Decide which variant the final snapshot gives for each outcome.
pub(crate) fn unlaunched_cancellation(
    outcome: UnlaunchedOutcome,
    snapshot: ExecutionSnapshot,
) -> UnlaunchedCancellation {
    match outcome {
        UnlaunchedOutcome::Cancelled => UnlaunchedCancellation::Cancelled(snapshot),
        UnlaunchedOutcome::AlreadyTerminal => UnlaunchedCancellation::AlreadyTerminal(snapshot),
        // A terminal receipt is immutable proof even while a finalization-only
        // worker still holds worker.lock. Attach never gains no-effect proof.
        UnlaunchedOutcome::NotProven
            if matches!(snapshot.record.request, ExecutionRequest::Start(_))
                && snapshot.record.receipt.is_some() =>
        {
            UnlaunchedCancellation::AlreadyTerminal(snapshot)
        }
        UnlaunchedOutcome::NotProven => UnlaunchedCancellation::NotProven(snapshot),
    }
}
