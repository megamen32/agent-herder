use super::*;

fn recovered(kind: &str) -> RecoveredCreate {
    use crate::domain::address::{InstanceRef, NodeRef, SessionAddress};
    let address = SessionAddress {
        instance: InstanceRef {
            node: NodeRef("node".into()),
            instance_id: "instance".into(),
        },
        native_session_id: "native".into(),
    };
    match kind {
        "missing" => RecoveredCreate::Missing,
        "conflict" => RecoveredCreate::Conflict,
        "pending" => RecoveredCreate::Pending,
        "unknown" => RecoveredCreate::Unknown,
        "not_sent" => RecoveredCreate::DefinitelyNotSent {
            task_id: "task".into(),
            diagnostic: Some("diagnostic".into()),
        },
        _ => RecoveredCreate::Created {
            native_input: None,
            task_id: "task".into(),
            session: SessionRef("session".into()),
            address,
        },
    }
}

#[test]
fn recovered_create_preserves_every_existing_outcome() {
    for (input, expected) in [
        ("missing", RecoveryDecision::Missing),
        ("conflict", RecoveryDecision::Conflict),
        ("pending", RecoveryDecision::Pending),
        ("unknown", RecoveryDecision::Unknown),
        (
            "not_sent",
            RecoveryDecision::DefinitelyNotSent(Some("diagnostic".into())),
        ),
        (
            "created",
            RecoveryDecision::Created(SessionRef("session".into())),
        ),
    ] {
        assert_eq!(recovered_create(recovered(input)), expected, "{input}");
    }
}

#[test]
fn native_create_preserves_every_existing_outcome() {
    for (input, expected) in [
        (
            CreateResult::Created(SessionRef("s".into())),
            NativeCreateDecision::Created(SessionRef("s".into())),
        ),
        (
            CreateResult::DefinitelyNotSent {
                reason: "busy".into(),
            },
            NativeCreateDecision::DefinitelyNotSent("busy".into()),
        ),
        (CreateResult::Unknown, NativeCreateDecision::Unknown),
        (CreateResult::Existing, NativeCreateDecision::Existing),
    ] {
        assert_eq!(native_create(input), expected);
    }
}

#[test]
fn only_start_and_queue_are_valid_initial_modes() {
    for (mode, expected) in [
        (SendMode::Current, false),
        (SendMode::Queue, true),
        (SendMode::Start, true),
    ] {
        assert_eq!(valid_initial_delivery_mode(mode), expected);
    }
}

#[test]
fn mode_drift_requires_admitted_or_confirmed_receipt_and_matching_alternate() {
    for (state, receipt, alternate, expected) in [
        ("admitted", true, true, true),
        ("confirmed", true, true, true),
        ("admitted", false, true, false),
        ("confirmed", true, false, false),
        ("unknown", true, true, false),
        ("rejected", true, true, false),
        ("pending", true, true, false),
        ("Admitted", true, true, false),
    ] {
        assert_eq!(
            mode_drift_is_compatible(state, receipt, alternate),
            expected,
            "{state}/{receipt}/{alternate}"
        );
    }
}

#[test]
fn rejected_delivery_preserves_raw_and_projected_diagnostic_encodings() {
    for (completed, value, expected) in [
        (
            false,
            serde_json::json!({"native_submit":"definitely_not_sent","outcome":"stopped_before_handoff"}),
            RejectedDelivery::StoppedBeforeHandoff,
        ),
        (
            false,
            serde_json::json!({"native_submit":"definitely_not_sent","outcome":"rejected"}),
            RejectedDelivery::DefinitelyNotSent,
        ),
        (
            true,
            serde_json::json!({"isError":true,"structuredContent":{"effect":"none","retry":"forbidden","code":"human_stop_active"}}),
            RejectedDelivery::StoppedBeforeHandoff,
        ),
        (
            true,
            serde_json::json!({"isError":true,"structuredContent":{"effect":"none","retry":"forbidden","code":"adapter_refused"}}),
            RejectedDelivery::DefinitelyNotSent,
        ),
        (
            false,
            serde_json::json!({"isError":true,"structuredContent":{"effect":"none","retry":"forbidden","code":"adapter_refused"}}),
            RejectedDelivery::Other,
        ),
        (
            true,
            serde_json::json!({"native_submit":"definitely_not_sent","outcome":"other"}),
            RejectedDelivery::Other,
        ),
        (true, serde_json::json!({}), RejectedDelivery::Other),
    ] {
        assert_eq!(rejected_delivery(completed, &value), expected);
    }
}

#[test]
fn payload_binding_conflicts_only_without_exact_or_compatible_match() {
    for (exact, drift, expected) in [
        (true, false, false),
        (true, true, false),
        (false, true, false),
        (false, false, true),
    ] {
        assert_eq!(payload_binding_conflicts(exact, drift), expected);
    }
}

#[test]
fn child_recovery_requires_a_created_record_with_a_native_input() {
    use crate::domain::address::{InstanceRef, NodeRef, SessionAddress};
    let address = SessionAddress {
        instance: InstanceRef {
            node: NodeRef("node".into()),
            instance_id: "instance".into(),
        },
        native_session_id: "native".into(),
    };
    for (input, expected) in [
        (
            RecoveredCreate::Created {
                native_input: Some("first-input".into()),
                task_id: "task".into(),
                session: SessionRef("session".into()),
                address: address.clone(),
            },
            ChildRecoveryDecision::Admitted {
                native_id: "first-input".into(),
                address: address.clone(),
            },
        ),
        (
            RecoveredCreate::Created {
                native_input: None,
                task_id: "task".into(),
                session: SessionRef("session".into()),
                address: address.clone(),
            },
            ChildRecoveryDecision::Unknown,
        ),
        (RecoveredCreate::Missing, ChildRecoveryDecision::Unknown),
        (RecoveredCreate::Pending, ChildRecoveryDecision::Unknown),
        (RecoveredCreate::Unknown, ChildRecoveryDecision::Unknown),
        (RecoveredCreate::Conflict, ChildRecoveryDecision::Unknown),
    ] {
        assert_eq!(child_recovery(input), expected);
    }
}

#[test]
fn dispatch_outcome_maps_every_dispatch_and_target_error() {
    use crate::{application::reconcile::DurableDispatch, application::target::TargetError};
    let session = SessionRef("session".into());
    let receipt = crate::domain::adapter::NativeReceipt {
        target: crate::domain::address::SessionAddress {
            instance: crate::domain::address::InstanceRef {
                node: crate::domain::address::NodeRef("node".into()),
                instance_id: "instance".into(),
            },
            native_session_id: "native".into(),
        },
        native_id: "receipt".into(),
    };
    let browser = crate::domain::adapter::BrowserSendDiagnostic::from_pair(
        "before_click",
        "script_outcome_unknown",
    )
    .unwrap();
    for (result, expected) in [
        (Ok(DurableDispatch::Admitted(receipt.clone())), "admitted"),
        (
            Ok(DurableDispatch::TurnFailed {
                receipt: None,
                reason: "failed".into(),
            }),
            "turn_failed",
        ),
        (Ok(DurableDispatch::DefinitelyNotSent(None)), "not_sent"),
        (Ok(DurableDispatch::StoppedBeforeHandoff), "stopped"),
        (
            Ok(DurableDispatch::BrowserOutcomeUnknown(browser.clone())),
            "browser_unknown",
        ),
        (Ok(DurableDispatch::Unknown), "unknown"),
        (Ok(DurableDispatch::NotClaimed), "unknown"),
        (
            Err(TargetError::AttachmentsUnsupported("unsupported")),
            "not_sent",
        ),
        (Err(TargetError::InvalidAttachments("invalid")), "not_sent"),
        (Err(TargetError::Busy), "unknown"),
    ] {
        let outcome = dispatch_outcome(session.clone(), result);
        let actual = match outcome {
            CreatePromptOutcome::Admitted { .. } => "admitted",
            CreatePromptOutcome::DeliveryTurnFailed { .. } => "turn_failed",
            CreatePromptOutcome::DeliveryDefinitelyNotSent { .. } => "not_sent",
            CreatePromptOutcome::StoppedBeforeHandoff { .. } => "stopped",
            CreatePromptOutcome::DeliveryBrowserOutcomeUnknown { .. } => "browser_unknown",
            CreatePromptOutcome::DeliveryNotSent { .. } => "not_sent",
            CreatePromptOutcome::DeliveryUnknownOrBlocked { .. } => "unknown",
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(actual, expected);
    }
}

#[test]
fn exact_session_write_grant_rejects_wrong_principal_action_and_resource() {
    use crate::auth::identity::{Action, Grant, PrincipalId, PrivateResource};
    let principal = PrincipalId("p".into());
    let session = SessionRef("s".into());
    let exact = Grant {
        principal: principal.clone(),
        action: Action::Write,
        resource: PrivateResource::Session(session.clone()),
    };
    let other_principal = Grant {
        principal: PrincipalId("other".into()),
        ..exact.clone()
    };
    let read = Grant {
        action: Action::Read,
        ..exact.clone()
    };
    let other_session = Grant {
        resource: PrivateResource::Session(SessionRef("other".into())),
        ..exact.clone()
    };
    for (grant, expected) in [
        (exact, true),
        (other_principal, false),
        (read, false),
        (other_session, false),
    ] {
        assert_eq!(
            exact_session_write_grant(&grant, &principal, &session),
            expected
        );
    }
}

#[test]
fn authorization_failure_only_claims_no_send_when_intent_is_absent() {
    use AuthorizationFailure::*;
    for (unavailable, exists, expected) in [
        (true, Ok(false), Some(PolicyUnavailable)),
        (false, Ok(false), Some(GrantRequired)),
        (true, Ok(true), None),
        (false, Ok(true), None),
        (true, Err(()), None),
        (false, Err(()), None),
    ] {
        assert_eq!(authorization_failure(unavailable, exists), expected);
    }
}

#[test]
fn binding_question_requires_uncertainty_and_owner_confirmation() {
    for (uncertain, owner, expected) in [
        (true, true, true),
        (true, false, false),
        (false, true, false),
        (false, false, false),
    ] {
        assert_eq!(needs_binding_question(uncertain, owner), expected);
    }
}

#[test]
fn previous_state_recognizes_only_exact_durable_states() {
    for (state, expected) in [
        ("admitted", PreviousState::AdmittedOrConfirmed),
        ("confirmed", PreviousState::AdmittedOrConfirmed),
        ("unknown", PreviousState::Unknown),
        ("rejected", PreviousState::Other),
        ("pending", PreviousState::Other),
        ("ADMITTED", PreviousState::Other),
        ("", PreviousState::Other),
    ] {
        assert_eq!(previous_state(state), expected);
    }
}

#[test]
fn previous_diagnostic_eligibility_preserves_state_and_receipt_requirements() {
    for (state, receipt, expected) in [
        ("rejected", false, true),
        ("rejected", true, false),
        ("confirmed", false, false),
        ("unknown", false, false),
        ("Rejected", false, false),
    ] {
        assert_eq!(rejected_state_has_no_receipt(state, receipt), expected);
    }
    for (state, completed, expected) in [
        ("confirmed", true, true),
        ("confirmed", false, false),
        ("admitted", true, false),
        ("unknown", true, false),
    ] {
        assert_eq!(completed_turn_failure(state, completed), expected);
    }
    for (state, receipt, expected) in [
        ("unknown", false, true),
        ("unknown", true, false),
        ("confirmed", false, false),
        ("rejected", false, false),
    ] {
        assert_eq!(browser_unknown_without_receipt(state, receipt), expected);
    }
}

#[test]
fn replay_and_child_path_decisions_preserve_created_and_parent_rules() {
    assert!(is_replay(&recovered("created")));
    for input in ["missing", "conflict", "pending", "unknown", "not_sent"] {
        assert!(!is_replay(&recovered(input)), "{input}");
    }
    assert!(!child_prompt_path(false));
    assert!(child_prompt_path(true));
}

#[test]
fn first_prompt_mode_drift_accepts_either_start_or_queue_binding() {
    for (start, queue, expected) in [
        (false, false, false),
        (true, false, true),
        (false, true, true),
        (true, true, true),
    ] {
        assert_eq!(first_prompt_mode_drift_matches(start, queue), expected);
    }
}

#[test]
fn session_write_authorization_requires_both_policy_and_identity_approval() {
    for (policy, identity, expected) in [
        (true, true, false),
        (true, false, true),
        (false, true, true),
        (false, false, true),
    ] {
        assert_eq!(
            session_write_authorization_failed(policy, identity),
            expected
        );
    }
}

#[test]
fn binding_question_session_is_limited_to_uncertain_delivery_outcomes() {
    let session = SessionRef("session".into());
    for outcome in [
        CreatePromptOutcome::DeliveryBrowserOutcomeUnknown {
            session: session.clone(),
            diagnostic: crate::domain::adapter::BrowserSendDiagnostic::from_pair(
                "before_click",
                "script_outcome_unknown",
            )
            .unwrap(),
        },
        CreatePromptOutcome::DeliveryUnknownOrBlocked {
            session: session.clone(),
        },
    ] {
        assert_eq!(binding_question_session(&outcome), Some(&session));
    }
    for outcome in [
        CreatePromptOutcome::CreateUnknown,
        CreatePromptOutcome::Conflict,
        CreatePromptOutcome::StoppedBeforeHandoff {
            session: session.clone(),
        },
    ] {
        assert_eq!(binding_question_session(&outcome), None);
    }
}
