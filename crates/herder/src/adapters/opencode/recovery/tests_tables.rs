use super::*;
use super::tests::*;
use crate::domain::address::{InstanceRef, NodeRef};

#[test]
fn recovery_gate_boundary_table() {
    for (name, expected) in [
        ("exact", Ok(())),
        ("missing", Err(RecoveryRefusal::BoundaryChanged)),
        ("turn", Err(RecoveryRefusal::BoundaryChanged)),
        ("cwd", Err(RecoveryRefusal::BoundaryChanged)),
        ("ancestors", Err(RecoveryRefusal::BoundaryChanged)),
    ] {
        let before = recovery_gate_observation();
        let mut observed = recovery_gate_observation();
        match name {
            "turn" => observed.boundary.turn_id = "other".into(),
            "cwd" => observed.boundary.cwd = "/other".into(),
            "ancestors" => {
                observed
                    .boundary
                    .ancestors
                    .push(crate::domain::recovery::RecoveryAncestor {
                        address: SessionAddress {
                            instance: InstanceRef {
                                node: NodeRef("node".into()),
                                instance_id: "instance".into(),
                            },
                            native_session_id: "session".into(),
                        },
                        cwd: "/ancestor".into(),
                        turn_id: "ancestor".into(),
                    })
            }
            _ => {}
        }
        assert_eq!(
            recovery_step(RecoveryStepInput::Before {
                boundary: &before.boundary,
                observed: (name != "missing").then_some(&observed),
            }),
            expected,
            "{name}"
        );
    }
}

#[test]
fn recovery_gate_before_model_table() {
    for (name, expected) in [
        ("exact", Ok(())),
        ("missing", Err(RecoveryRefusal::BeforeModelChanged)),
        ("boundary", Err(RecoveryRefusal::BeforeModelChanged)),
        ("model-id", Err(RecoveryRefusal::BeforeModelChanged)),
        ("model-provider", Err(RecoveryRefusal::BeforeModelChanged)),
        (
            "variant-none-is-not-default",
            Err(RecoveryRefusal::BeforeModelChanged),
        ),
        ("project", Err(RecoveryRefusal::BeforeModelChanged)),
        ("idle-only", Ok(())),
    ] {
        let before = recovery_gate_observation();
        let mut observed = recovery_gate_observation();
        match name {
            "boundary" => observed.boundary.turn_id = "other".into(),
            "model-id" => observed.model.id = "other".into(),
            "model-provider" => observed.model.provider = "other".into(),
            "variant-none-is-not-default" => observed.model.variant = Some("default".into()),
            "project" => observed.project_id = "other".into(),
            "idle-only" => observed.idle_at = Some(999),
            _ => {}
        }
        assert_eq!(
            recovery_step(RecoveryStepInput::BeforeModel {
                boundary: &before.boundary,
                before: &before,
                observed: (name != "missing").then_some(&observed),
            }),
            expected,
            "{name}"
        );
    }
}

#[test]
fn recovery_gate_before_admission_table() {
    for (name, switch, expected) in [
        ("same-exact", false, Ok(())),
        ("switched-exact", true, Ok(())),
        (
            "missing",
            false,
            Err(RecoveryRefusal::BeforeAdmissionChanged),
        ),
        (
            "boundary",
            false,
            Err(RecoveryRefusal::BeforeAdmissionChanged),
        ),
        ("idle", false, Err(RecoveryRefusal::BeforeAdmissionChanged)),
        (
            "project",
            false,
            Err(RecoveryRefusal::BeforeAdmissionChanged),
        ),
        (
            "provider",
            false,
            Err(RecoveryRefusal::BeforeAdmissionChanged),
        ),
        ("model", false, Err(RecoveryRefusal::BeforeAdmissionChanged)),
        (
            "same-route-variant",
            false,
            Err(RecoveryRefusal::BeforeAdmissionChanged),
        ),
        ("switched-variant", true, Ok(())),
        (
            "switched-idle",
            true,
            Err(RecoveryRefusal::BeforeAdmissionChanged),
        ),
    ] {
        let before = recovery_gate_observation();
        let mut observed = recovery_gate_observation();
        let model = if switch { "next" } else { "main" };
        let route = RecoveryRoute {
            provider: "fixture".into(),
            model: Some(model.into()),
        };
        observed.model.id = model.into();
        match name {
            "boundary" => observed.boundary.turn_id = "other".into(),
            "idle" | "switched-idle" => observed.idle_at = Some(999),
            "project" => observed.project_id = "other".into(),
            "provider" => observed.model.provider = "other".into(),
            "model" => observed.model.id = "other".into(),
            "same-route-variant" | "switched-variant" => {
                observed.model.variant = Some("default".into())
            }
            _ => {}
        }
        assert_eq!(
            recovery_step(RecoveryStepInput::BeforeAdmission {
                boundary: &before.boundary,
                before: &before,
                route: &route,
                model,
                switch,
                observed: (name != "missing").then_some(&observed),
            }),
            expected,
            "{name}"
        );
    }
}

#[test]
fn recovery_gate_permission_and_quota_table() {
    for (checkpoint, refusal) in [
        (
            RecoveryCheckpoint::Initial,
            RecoveryRefusal::InvalidRouteOrPermit,
        ),
        (
            RecoveryCheckpoint::Model,
            RecoveryRefusal::BeforeModelChanged,
        ),
        (
            RecoveryCheckpoint::Admission,
            RecoveryRefusal::BeforeAdmissionChanged,
        ),
    ] {
        for (permitted, expected) in [(true, Ok(())), (false, Err(refusal))] {
            assert_eq!(
                recovery_step(RecoveryStepInput::Permission {
                    checkpoint,
                    permitted
                }),
                expected
            );
        }
    }
    for (checkpoint, refusal) in [
        (QuotaCheckpoint::Before, RecoveryRefusal::QuotaUnconfirmed),
        (
            QuotaCheckpoint::AfterModel,
            RecoveryRefusal::QuotaBindingChanged,
        ),
    ] {
        for (confirmed, expected) in [(true, Ok(())), (false, Err(refusal))] {
            assert_eq!(
                recovery_step(RecoveryStepInput::QuotaVerified {
                    checkpoint,
                    confirmed
                }),
                expected
            );
        }
    }
}

#[test]
fn recovery_gate_ack_and_budget_table() {
    for (status, expected) in [
        (Some(204), Ok(())),
        (Some(200), Err(RecoveryRefusal::ModelSelectionUnknown)),
        (Some(500), Err(RecoveryRefusal::ModelSelectionUnknown)),
        (None, Err(RecoveryRefusal::ModelSelectionUnknown)),
    ] {
        assert_eq!(
            recovery_step(RecoveryStepInput::ModelAck { status }),
            expected
        );
    }
    for (remaining, expected) in [
        (Duration::ZERO, Err(RecoveryRefusal::BeforeAdmissionChanged)),
        (Duration::from_nanos(1), Ok(())),
        (Duration::from_millis(1), Ok(())),
    ] {
        assert_eq!(
            recovery_step(RecoveryStepInput::Budget { remaining }),
            expected
        );
    }
}

#[test]
fn recovery_gate_refusal_mapping_table() {
    for (refusal, message, unknown) in [
        (
            RecoveryRefusal::InvalidKey,
            "invalid OpenCode recovery request key",
            false,
        ),
        (
            RecoveryRefusal::InvalidInput,
            "invalid OpenCode recovery input or reserve",
            false,
        ),
        (
            RecoveryRefusal::ExactModelRequired,
            "OpenCode recovery requires an exact model",
            false,
        ),
        (
            RecoveryRefusal::InvalidRouteOrPermit,
            "OpenCode recovery route or owner permit is invalid",
            false,
        ),
        (
            RecoveryRefusal::BoundaryChanged,
            "OpenCode recovery boundary is no longer current",
            false,
        ),
        (
            RecoveryRefusal::QuotaUnconfirmed,
            "OpenCode recovery quota or credential is unconfirmed",
            false,
        ),
        (
            RecoveryRefusal::BeforeModelChanged,
            "OpenCode recovery changed before model selection",
            false,
        ),
        (
            RecoveryRefusal::ModelSelectionUnknown,
            "OpenCode model selection outcome is unknown",
            true,
        ),
        (
            RecoveryRefusal::QuotaBindingChanged,
            "OpenCode quota binding changed after model selection",
            false,
        ),
        (
            RecoveryRefusal::BeforeAdmissionChanged,
            "OpenCode recovery state changed before synthetic admission",
            false,
        ),
    ] {
        let expected = if unknown {
            SubmitError::OutcomeUnknown {
                receipt: None,
                reason: message.to_owned(),
            }
        } else {
            SubmitError::DefinitelyNotSent {
                reason: message.to_owned(),
            }
        };
        assert_eq!(SubmitError::from(refusal), expected);
    }
}

