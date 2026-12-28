use super::{ExecutionState, WorkerBackend};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PrepareDecision {
    Reuse,
    Conflict,
    Create,
}

pub(super) fn prepare_decision(saved_hash: Option<&str>, requested_hash: &str) -> PrepareDecision {
    match saved_hash {
        Some(saved) if saved == requested_hash => PrepareDecision::Reuse,
        Some(_) => PrepareDecision::Conflict,
        None => PrepareDecision::Create,
    }
}

pub(super) fn missing_private_input(needs_input: bool, has_input: bool) -> bool {
    needs_input && !has_input
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LaunchDecision {
    Reconcile,
    ObserveWorkerLock,
    Status,
    Launch,
}

pub(super) fn launch_decision(
    state: ExecutionState,
    has_receipt: bool,
    finalization_pending: bool,
    remote: bool,
    worker_lock_held: Option<bool>,
) -> LaunchDecision {
    if state != ExecutionState::Prepared && !(has_receipt && finalization_pending) && !remote {
        LaunchDecision::Reconcile
    } else if remote {
        match worker_lock_held {
            None => LaunchDecision::ObserveWorkerLock,
            Some(true) => LaunchDecision::Status,
            Some(false) => LaunchDecision::Launch,
        }
    } else {
        LaunchDecision::Launch
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SystemdDecision {
    Unavailable,
    Use,
    DoNotUse,
}

pub(super) fn systemd_decision(
    backend: WorkerBackend,
    remote: bool,
    available: bool,
) -> SystemdDecision {
    if backend == WorkerBackend::SystemdUser && !available {
        SystemdDecision::Unavailable
    } else if !remote && backend != WorkerBackend::Direct && available {
        SystemdDecision::Use
    } else {
        SystemdDecision::DoNotUse
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MarkerDecision {
    Keep,
    Write,
    Conflict,
}

pub(super) fn marker_decision(
    saved: Option<&serde_json::Value>,
    expected: &serde_json::Value,
) -> MarkerDecision {
    match saved {
        Some(saved) if saved == expected => MarkerDecision::Keep,
        Some(_) => MarkerDecision::Conflict,
        None => MarkerDecision::Write,
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum SpawnFailureFacts {
    Initial {
        use_systemd: bool,
        remote: bool,
        has_receipt: bool,
    },
    Reloaded {
        state: ExecutionState,
        has_receipt: bool,
    },
}

pub(super) fn may_record_launch_failed(facts: SpawnFailureFacts) -> bool {
    match facts {
        SpawnFailureFacts::Initial {
            use_systemd,
            remote,
            has_receipt,
        } => !use_systemd && !remote && !has_receipt,
        SpawnFailureFacts::Reloaded { state, has_receipt } => {
            state == ExecutionState::Prepared && !has_receipt
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_decision_table() {
        use PrepareDecision::*;
        for (saved, requested, expected) in [
            (None, "a", Create),
            (Some("a"), "a", Reuse),
            (Some("b"), "a", Conflict),
        ] {
            assert_eq!(prepare_decision(saved, requested), expected);
        }
    }

    #[test]
    fn missing_private_input_table() {
        for (needs, has, expected) in [
            (false, false, false),
            (false, true, false),
            (true, false, true),
            (true, true, false),
        ] {
            assert_eq!(missing_private_input(needs, has), expected);
        }
    }

    #[test]
    fn launch_decision_table() {
        use ExecutionState::*;
        use LaunchDecision::*;
        for (state, receipt, pending, remote, held, expected) in [
            (Prepared, false, false, false, None, Launch),
            (Prepared, true, true, false, None, Launch),
            (Starting, false, false, false, None, Reconcile),
            (Running, false, true, false, None, Reconcile),
            (Finished, true, false, false, None, Reconcile),
            (Unknown, false, false, false, None, Reconcile),
            (Finished, true, true, false, None, Launch),
            (Prepared, false, false, true, None, ObserveWorkerLock),
            (Finished, true, false, true, None, ObserveWorkerLock),
            (Running, false, false, true, Some(true), Status),
            (Finished, true, false, true, Some(false), Launch),
            (Prepared, false, false, false, Some(true), Launch),
        ] {
            assert_eq!(
                launch_decision(state, receipt, pending, remote, held),
                expected,
                "{state:?}, {receipt}, {pending}, {remote}, {held:?}"
            );
        }
    }

    #[test]
    fn systemd_decision_table() {
        use SystemdDecision::*;
        use WorkerBackend::*;
        for (backend, remote, available, expected) in [
            (Auto, false, true, Use),
            (Auto, false, false, DoNotUse),
            (Auto, true, true, DoNotUse),
            (Auto, true, false, DoNotUse),
            (Direct, false, true, DoNotUse),
            (Direct, false, false, DoNotUse),
            (Direct, true, true, DoNotUse),
            (Direct, true, false, DoNotUse),
            (SystemdUser, false, true, Use),
            (SystemdUser, false, false, Unavailable),
            (SystemdUser, true, true, DoNotUse),
            (SystemdUser, true, false, Unavailable),
            (LaunchdUser, false, true, Use),
            (LaunchdUser, false, false, DoNotUse),
            (LaunchdUser, true, true, DoNotUse),
            (LaunchdUser, true, false, DoNotUse),
        ] {
            assert_eq!(systemd_decision(backend, remote, available), expected);
        }
    }

    #[test]
    fn marker_decision_table() {
        use MarkerDecision::*;
        let marker = serde_json::json!({"version": 1, "execution_ref": "a"});
        let wrong_ref = serde_json::json!({"version": 1, "execution_ref": "b"});
        let wrong_version = serde_json::json!({"version": 2, "execution_ref": "a"});
        for (saved, expected) in [
            (None, Write),
            (Some(&marker), Keep),
            (Some(&wrong_ref), Conflict),
            (Some(&wrong_version), Conflict),
        ] {
            assert_eq!(marker_decision(saved, &marker), expected);
        }
    }

    #[test]
    fn may_record_launch_failed_table() {
        use ExecutionState::*;
        use SpawnFailureFacts::*;
        for (use_systemd, remote, has_receipt, expected) in [
            (false, false, false, true),
            (false, false, true, false),
            (false, true, false, false),
            (false, true, true, false),
            (true, false, false, false),
            (true, false, true, false),
            (true, true, false, false),
            (true, true, true, false),
        ] {
            assert_eq!(
                may_record_launch_failed(Initial {
                    use_systemd,
                    remote,
                    has_receipt
                }),
                expected
            );
        }
        for (state, has_receipt, expected) in [
            (Prepared, false, true),
            (Prepared, true, false),
            (Starting, false, false),
            (Running, false, false),
            (Finished, false, false),
            (Unknown, false, false),
            (Finished, true, false),
        ] {
            assert_eq!(
                may_record_launch_failed(Reloaded { state, has_receipt }),
                expected
            );
        }
    }
}
