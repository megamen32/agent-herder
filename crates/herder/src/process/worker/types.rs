use super::*;

pub(super) type SupervisionStop = (CompletionReason, u64, String);

#[derive(Debug)]
pub(super) enum HookObservation {
    NotObserved,
    Passed,
    Failed {
        reason: CompletionReason,
        detail: String,
    },
}

#[derive(Clone, Copy)]
pub(super) struct SupervisionFacts<'a> {
    pub(super) stop: Option<&'a SupervisionStop>,
    pub(super) isolation_failure: Option<&'a str>,
    pub(super) capture_failure: Option<&'a str>,
    pub(super) root_exited: bool,
    pub(super) root_observed: bool,
    pub(super) kernel_tree_empty: Option<bool>,
    pub(super) members_empty: Option<bool>,
    pub(super) heartbeat_applied: bool,
    pub(super) last_saved_ms: u64,
    pub(super) hook: &'a HookObservation,
    pub(super) cancellation_requested: Option<bool>,
    pub(super) deadline_ms: Option<u64>,
    pub(super) stop_grace_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StopSignal {
    Term,
    Kill,
}

impl StopSignal {
    pub(super) const fn as_os_signal(self) -> libc::c_int {
        match self {
            Self::Term => libc::SIGTERM,
            Self::Kill => libc::SIGKILL,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SupervisionAction {
    ObserveRoot,
    ObserveKernelTree,
    ObserveMembers,
    CompleteTree,
    RecordHeartbeat { persist: bool },
    ObserveHook,
    ObserveCancellation,
    Signal(StopSignal),
    Continue,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct SupervisionDecision {
    pub(super) stop: Option<SupervisionStop>,
    pub(super) action: SupervisionAction,
}
