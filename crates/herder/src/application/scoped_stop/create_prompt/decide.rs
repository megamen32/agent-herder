//! Pure policy decisions for fresh create and first-prompt delivery.
use crate::{
    application::{
        reconcile::DurableDispatch,
        scoped_stop::{create_prompt::CreatePromptOutcome, create_recovery::RecoveredCreate},
        target::{CreateResult, TargetError},
    },
    domain::{adapter::SendMode, address::SessionRef},
    error::Diagnostic,
};
use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RecoveryDecision {
    Missing,
    Conflict,
    Pending,
    Unknown,
    DefinitelyNotSent(Option<String>),
    Created(SessionRef),
}

pub(super) fn recovered_create(recovered: RecoveredCreate) -> RecoveryDecision {
    match recovered {
        RecoveredCreate::Missing => RecoveryDecision::Missing,
        RecoveredCreate::Conflict => RecoveryDecision::Conflict,
        RecoveredCreate::Pending => RecoveryDecision::Pending,
        RecoveredCreate::Unknown => RecoveryDecision::Unknown,
        RecoveredCreate::DefinitelyNotSent { diagnostic, .. } => {
            RecoveryDecision::DefinitelyNotSent(diagnostic)
        }
        RecoveredCreate::Created { session, .. } => RecoveryDecision::Created(session),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum NativeCreateDecision {
    Created(SessionRef),
    DefinitelyNotSent(String),
    Unknown,
    Existing,
}

pub(super) fn native_create(result: CreateResult) -> NativeCreateDecision {
    match result {
        CreateResult::Created(session) => NativeCreateDecision::Created(session),
        CreateResult::DefinitelyNotSent { reason } => {
            NativeCreateDecision::DefinitelyNotSent(reason)
        }
        CreateResult::Unknown => NativeCreateDecision::Unknown,
        CreateResult::Existing => NativeCreateDecision::Existing,
    }
}

pub(super) fn valid_initial_delivery_mode(mode: SendMode) -> bool {
    matches!(mode, SendMode::Start | SendMode::Queue)
}

/// An admitted receipt tolerates Start/Queue drift; all other states require
/// the exact payload binding.
pub(super) fn mode_drift_is_compatible(
    state: &str,
    has_receipt: bool,
    alternate_mode_matches: bool,
) -> bool {
    matches!(state, "admitted" | "confirmed") && has_receipt && alternate_mode_matches
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RejectedDelivery {
    StoppedBeforeHandoff,
    DefinitelyNotSent,
    Other,
}

/// Preserve both historical diagnostic encodings used by durable replays.
pub(super) fn rejected_delivery(task_completed: bool, value: &Value) -> RejectedDelivery {
    let raw_no_send = value["native_submit"] == "definitely_not_sent";
    let projected = task_completed
        && value["isError"] == true
        && value["structuredContent"]["effect"] == "none"
        && value["structuredContent"]["retry"] == "forbidden";
    if (raw_no_send && value["outcome"] == "stopped_before_handoff")
        || (projected && value["structuredContent"]["code"] == "human_stop_active")
    {
        RejectedDelivery::StoppedBeforeHandoff
    } else if (raw_no_send && value["outcome"] == "rejected")
        || (projected && value["structuredContent"]["code"] == "adapter_refused")
    {
        RejectedDelivery::DefinitelyNotSent
    } else {
        RejectedDelivery::Other
    }
}

pub(super) fn payload_binding_conflicts(exact_match: bool, mode_drift_compatible: bool) -> bool {
    !exact_match && !mode_drift_compatible
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ChildRecoveryDecision {
    Admitted {
        native_id: String,
        address: crate::domain::address::SessionAddress,
    },
    Unknown,
}

pub(super) fn child_recovery(recovered: RecoveredCreate) -> ChildRecoveryDecision {
    match recovered {
        RecoveredCreate::Created {
            native_input: Some(native_id),
            address,
            ..
        } => ChildRecoveryDecision::Admitted { native_id, address },
        _ => ChildRecoveryDecision::Unknown,
    }
}

pub(super) fn exact_session_write_grant(
    grant: &crate::auth::identity::Grant,
    principal: &crate::auth::identity::PrincipalId,
    session: &SessionRef,
) -> bool {
    use crate::auth::identity::{Action, PrivateResource};
    grant.principal == *principal
        && grant.action == Action::Write
        && grant.resource == PrivateResource::Session(session.clone())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AuthorizationFailure {
    PolicyUnavailable,
    GrantRequired,
}

pub(super) fn authorization_failure(
    policy_unavailable: bool,
    intent_exists: Result<bool, ()>,
) -> Option<AuthorizationFailure> {
    match intent_exists {
        Ok(false) => Some(if policy_unavailable {
            AuthorizationFailure::PolicyUnavailable
        } else {
            AuthorizationFailure::GrantRequired
        }),
        Ok(true) | Err(()) => None,
    }
}

pub(super) fn needs_binding_question(
    outcome_is_uncertain: bool,
    candidate_needs_owner: bool,
) -> bool {
    outcome_is_uncertain && candidate_needs_owner
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PreviousState {
    AdmittedOrConfirmed,
    Unknown,
    Other,
}

pub(super) fn previous_state(state: &str) -> PreviousState {
    match state {
        "admitted" | "confirmed" => PreviousState::AdmittedOrConfirmed,
        "unknown" => PreviousState::Unknown,
        _ => PreviousState::Other,
    }
}

pub(super) fn rejected_state_has_no_receipt(state: &str, has_receipt: bool) -> bool {
    state == "rejected" && !has_receipt
}

pub(super) fn completed_turn_failure(state: &str, task_completed: bool) -> bool {
    state == "confirmed" && task_completed
}

pub(super) fn browser_unknown_without_receipt(state: &str, has_receipt: bool) -> bool {
    state == "unknown" && !has_receipt
}

pub(super) fn is_replay(recovered: &RecoveredCreate) -> bool {
    matches!(recovered, RecoveredCreate::Created { .. })
}

pub(super) fn child_prompt_path(has_parent: bool) -> bool {
    has_parent
}

pub(super) fn first_prompt_mode_drift_matches(start_matches: bool, queue_matches: bool) -> bool {
    start_matches || queue_matches
}

pub(super) fn session_write_authorization_failed(
    policy_available: bool,
    identity_authorized: bool,
) -> bool {
    !policy_available || !identity_authorized
}

pub(super) fn binding_question_session(outcome: &CreatePromptOutcome) -> Option<&SessionRef> {
    match outcome {
        CreatePromptOutcome::DeliveryBrowserOutcomeUnknown { session, .. }
        | CreatePromptOutcome::DeliveryUnknownOrBlocked { session } => Some(session),
        _ => None,
    }
}

pub(super) fn dispatch_outcome(
    session: SessionRef,
    result: Result<DurableDispatch, TargetError>,
) -> CreatePromptOutcome {
    match result {
        Ok(DurableDispatch::Admitted(receipt)) => CreatePromptOutcome::Admitted {
            session,
            receipt,
            recovered: false,
        },
        Ok(DurableDispatch::TurnFailed { receipt, reason }) => {
            CreatePromptOutcome::DeliveryTurnFailed {
                session,
                diagnostic: super::super::turn_failed::diagnostic(
                    &reason,
                    receipt.as_ref().map(|r| r.native_id.as_str()),
                ),
            }
        }
        Ok(DurableDispatch::DefinitelyNotSent(reason)) => {
            CreatePromptOutcome::DeliveryDefinitelyNotSent { session, reason }
        }
        Err(TargetError::AttachmentsUnsupported(reason)) => CreatePromptOutcome::DeliveryNotSent {
            session,
            diagnostic: Diagnostic::attachments_unsupported(reason),
        },
        Err(TargetError::InvalidAttachments(reason)) => CreatePromptOutcome::DeliveryNotSent {
            session,
            diagnostic: Diagnostic::invalid_attachments(reason),
        },
        Ok(DurableDispatch::StoppedBeforeHandoff) => {
            CreatePromptOutcome::StoppedBeforeHandoff { session }
        }
        Ok(DurableDispatch::BrowserOutcomeUnknown(diagnostic)) => {
            CreatePromptOutcome::DeliveryBrowserOutcomeUnknown {
                session,
                diagnostic,
            }
        }
        Ok(DurableDispatch::Unknown | DurableDispatch::NotClaimed) | Err(_) => {
            CreatePromptOutcome::DeliveryUnknownOrBlocked { session }
        }
    }
}

#[cfg(test)]
#[path = "decide_tests.rs"]
mod tests;
