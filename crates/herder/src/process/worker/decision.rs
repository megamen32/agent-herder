use super::*;

/// Choose observations and stop actions from one cycle's data and fixed time.
pub(super) fn supervision_decision(
    now_ms: u64,
    facts: SupervisionFacts<'_>,
) -> SupervisionDecision {
    let mut stop = facts.stop.cloned().or_else(|| {
        facts
            .isolation_failure
            .or(facts.capture_failure)
            .map(|detail| (CompletionReason::ObservationLost, now_ms, detail.to_owned()))
    });
    let observation = if !facts.root_exited && !facts.root_observed {
        Some(SupervisionAction::ObserveRoot)
    } else if facts.root_exited && facts.kernel_tree_empty.is_none() {
        Some(SupervisionAction::ObserveKernelTree)
    } else if facts.members_empty.is_none() {
        Some(SupervisionAction::ObserveMembers)
    } else {
        None
    };
    if let Some(action) = observation {
        return SupervisionDecision { stop, action };
    }
    // Completion proof wins before any fresh heartbeat, hook, cancel or deadline.
    if facts.root_exited
        && facts.kernel_tree_empty == Some(true)
        && facts.members_empty == Some(true)
    {
        return SupervisionDecision {
            stop,
            action: SupervisionAction::CompleteTree,
        };
    }
    if !facts.heartbeat_applied {
        return SupervisionDecision {
            stop,
            action: SupervisionAction::RecordHeartbeat {
                persist: now_ms.saturating_sub(facts.last_saved_ms) >= 500,
            },
        };
    }
    if stop.is_none() {
        match facts.hook {
            HookObservation::NotObserved => {
                return SupervisionDecision {
                    stop,
                    action: SupervisionAction::ObserveHook,
                };
            }
            HookObservation::Passed => {}
            HookObservation::Failed { reason, detail } => {
                stop = Some((*reason, now_ms, detail.clone()));
            }
        }
    }
    if stop.is_none() {
        match facts.cancellation_requested {
            None => {
                return SupervisionDecision {
                    stop,
                    action: SupervisionAction::ObserveCancellation,
                };
            }
            Some(true) => {
                stop = Some((
                    CompletionReason::Cancelled,
                    now_ms,
                    "execution cancellation requested".into(),
                ));
            }
            Some(false) if facts.deadline_ms.is_some_and(|deadline| now_ms >= deadline) => {
                stop = Some((
                    CompletionReason::TimedOut,
                    now_ms,
                    "absolute execution deadline reached".into(),
                ));
            }
            Some(false) => {}
        }
    }
    let action = match &stop {
        Some((_, since, _)) if now_ms.saturating_sub(*since) >= facts.stop_grace_ms => {
            SupervisionAction::Signal(StopSignal::Kill)
        }
        Some(_) => SupervisionAction::Signal(StopSignal::Term),
        None => SupervisionAction::Continue,
    };
    SupervisionDecision { stop, action }
}
