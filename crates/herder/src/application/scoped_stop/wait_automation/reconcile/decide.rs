//! Pure reconciliation decisions. Facts are collected by reconcile.rs;
//! this module performs no I/O and mutates no persisted state.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DependencyTurnSelection {
    Pinned(NativeTurn),
    Successor(String),
    Registered,
}

pub(super) fn continuation_unsupported(
    phase: &str,
    is_cloud_session: bool,
    supported: bool,
) -> bool {
    phase == "armed" && !is_cloud_session && !supported
}

pub(super) fn cancel_validation_error(code: &str) -> bool {
    matches!(
        code,
        "human_stop_active" | "human_stop_generation_changed" | "session_binding_changed"
    )
}

pub(super) fn unknown_recovery(recovery: &str) -> bool {
    recovery == "delivery_unknown"
}

pub(super) fn dependency_turn_selection(
    next: bool,
    pinned: Option<&NativeTurn>,
    baseline: Option<&NativeTurn>,
) -> DependencyTurnSelection {
    if !next {
        return DependencyTurnSelection::Registered;
    }
    if let Some(pinned) = pinned {
        return DependencyTurnSelection::Pinned(pinned.clone());
    }
    match baseline {
        Some(turn) => DependencyTurnSelection::Successor(turn.turn_id.clone()),
        None => DependencyTurnSelection::Registered,
    }
}

pub(super) fn dependency_waiting_message(next: bool) -> &'static str {
    if next {
        "waiting for next native turn"
    } else {
        "waiting for the registered turn to complete"
    }
}

pub(super) fn delivery_has_no_effect(effect: Option<&Value>) -> bool {
    effect == Some(&json!("none"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloudSendDecision {
    Confirmed,
    Failed,
    Unconfirmed,
}

pub(super) fn cloud_send_decision(confirmed: bool, error_code: Option<&str>) -> CloudSendDecision {
    if confirmed {
        CloudSendDecision::Confirmed
    } else if error_code.is_some() {
        CloudSendDecision::Failed
    } else {
        CloudSendDecision::Unconfirmed
    }
}

pub(super) fn needs_completion_timestamp(phase: &str, completed_at: Option<&str>) -> bool {
    matches!(phase, "confirmed" | "rejected") && completed_at.is_none()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReconcileTrigger {
    Timer,
    SessionCompletion,
    ExternalObservation,
}

pub(super) fn reconcile_trigger(has_due_time: bool, kind: &str) -> ReconcileTrigger {
    if has_due_time {
        ReconcileTrigger::Timer
    } else if kind == "session_completion" {
        ReconcileTrigger::SessionCompletion
    } else {
        ReconcileTrigger::ExternalObservation
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DependencyUpdate {
    Waiting,
    Completed,
    PinnedAndWaiting,
    PinnedAndCompleted,
}

pub(super) fn dependency_update(
    successor_requested: bool,
    selected: Option<&NativeTurn>,
    observed: &NativeTurn,
) -> DependencyUpdate {
    match (
        successor_requested
            && resume_after::matches_dependency(
                selected.map(|turn| turn.turn_id.as_str()),
                true,
                &observed.turn_id,
            ),
        wait_sources::completion_turn_matches(selected, observed),
    ) {
        (false, false) => DependencyUpdate::Waiting,
        (false, true) => DependencyUpdate::Completed,
        (true, false) => DependencyUpdate::PinnedAndWaiting,
        (true, true) => DependencyUpdate::PinnedAndCompleted,
    }
}
