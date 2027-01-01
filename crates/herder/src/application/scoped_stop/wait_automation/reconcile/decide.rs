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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RetryDecision {
    Retry,
    PreserveUnknown,
}

pub(super) fn retry_decision(recovery: &str) -> RetryDecision {
    if recovery == "delivery_unknown" {
        RetryDecision::PreserveUnknown
    } else {
        RetryDecision::Retry
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseDecision<'a> {
    Continue,
    CancelValidation(&'a str),
    Expired,
}

pub(super) fn close_decision(validation_error: Option<&str>, expired: bool) -> CloseDecision<'_> {
    if let Some(code) = validation_error.filter(|code| cancel_validation_error(code)) {
        CloseDecision::CancelValidation(code)
    } else if expired {
        CloseDecision::Expired
    } else {
        CloseDecision::Continue
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeliveryDecision {
    Retry,
    PreserveUnknown,
}

pub(super) fn delivery_decision(effect: Option<&Value>) -> DeliveryDecision {
    if effect == Some(&json!("none")) {
        DeliveryDecision::Retry
    } else {
        DeliveryDecision::PreserveUnknown
    }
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

/// Whether a registered rule needs another reconciliation pass.
/// The driver owns the cadence; a retry means its next ordinary tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::application::scoped_stop::wait_automation) enum NextCheck {
    NothingUntilChange,
    ReconcileOnNextDriverTick,
}

pub(in crate::application::scoped_stop::wait_automation) fn next_check(
    state: Result<(u64, WaitState)>,
    intent: Result<Option<String>>,
) -> NextCheck {
    let (Ok((_, state)), Ok(intent)) = (state, intent) else {
        return NextCheck::ReconcileOnNextDriverTick;
    };
    match intent.as_deref() {
        None if state.settled() && state.delivery_task.is_none() => NextCheck::NothingUntilChange,
        Some(phase @ ("confirmed" | "rejected"))
            if state.phase == phase
                && state.delivery_task.is_some()
                && state.completed_at.is_some() =>
        {
            NextCheck::NothingUntilChange
        }
        _ => NextCheck::ReconcileOnNextDriverTick,
    }
}
