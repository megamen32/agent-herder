use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LostSupervisorRequest {
    Start,
    Attach,
    RemoteStart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkerObservation {
    Missing,
    NotObserved,
    Observed(ProcessObservation),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LostSupervisorScope {
    pub(crate) rebooted: bool,
    pub(crate) empty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LostSupervisorFacts {
    pub(crate) request: LostSupervisorRequest,
    pub(crate) state: ExecutionState,
    pub(crate) has_receipt: bool,
    pub(crate) worker_lock_held: bool,
    pub(crate) worker: WorkerObservation,
    pub(crate) scope: Option<LostSupervisorScope>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LostSupervisorEvidence {
    BootChanged,
    EmptyOwnedScope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LostSupervisorDecision {
    Keep,
    ObserveWorker,
    ObserveScope,
    MarkUnknown,
    FinishObservationLost(LostSupervisorEvidence),
}

/// True when a local start that lost its supervisor has no recorded process
/// left: the supervisor, the root process and every member it ever observed are
/// gone. Only a stop request may rely on this; it is not an exit status, and
/// the execution is never replayed.
pub(crate) fn lost_tree_gone(
    record: &ExecutionRecord,
    worker_lock_held: bool,
    observe: impl Fn(&ProcessIdentity) -> ProcessObservation,
) -> bool {
    matches!(record.request, ExecutionRequest::Start(_))
        && record.state == ExecutionState::Unknown
        && record.receipt.is_none()
        && !worker_lock_held
        && record.worker.is_some()
        && record.process.is_some()
        && record
            .worker
            .iter()
            .chain(record.process.iter())
            .chain(record.observed_members.iter())
            .all(|identity| observe(identity) == ProcessObservation::Gone)
}

pub(crate) fn lost_supervisor_decision(facts: LostSupervisorFacts) -> LostSupervisorDecision {
    if facts.request == LostSupervisorRequest::RemoteStart
        || !matches!(
            facts.state,
            ExecutionState::Starting | ExecutionState::Running | ExecutionState::Unknown
        )
        || facts.has_receipt
        || facts.worker_lock_held
    {
        return LostSupervisorDecision::Keep;
    }
    match facts.worker {
        WorkerObservation::Missing
        | WorkerObservation::Observed(ProcessObservation::Alive | ProcessObservation::Unknown) => {
            return LostSupervisorDecision::Keep;
        }
        WorkerObservation::NotObserved => return LostSupervisorDecision::ObserveWorker,
        WorkerObservation::Observed(ProcessObservation::Gone) => {}
    }
    let Some(scope) = facts.scope else {
        return LostSupervisorDecision::ObserveScope;
    };
    if facts.request == LostSupervisorRequest::Start {
        if scope.rebooted {
            return LostSupervisorDecision::FinishObservationLost(
                LostSupervisorEvidence::BootChanged,
            );
        }
        if scope.empty {
            return LostSupervisorDecision::FinishObservationLost(
                LostSupervisorEvidence::EmptyOwnedScope,
            );
        }
    }
    LostSupervisorDecision::MarkUnknown
}
