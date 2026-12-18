use super::{decide::*, fixtures::*, types::*};
use crate::process::{remote::*, *};
use std::{io, path::Path};

#[test]
fn endpoint_transition_table() {
    use EndpointDecision::*;
    let config = config();
    let config_hash = "d".repeat(64);
    let handle = handle(&config);
    let prepare = request(RemoteAction::Prepare {
        controller_payload_hash: "c".repeat(64),
        command: command(),
    });
    let permit = StartPermit {
        boot_id: "boot-one".into(),
        observed_boot_ms: 100,
        expires_boot_ms: 200,
    };
    let start = request(RemoteAction::Start {
        handle: handle.clone(),
        permit: permit.clone(),
    });
    let reconcile = request(RemoteAction::Reconcile {
        handle: handle.clone(),
    });
    let status = request(RemoteAction::Status {
        handle: handle.clone(),
    });
    let cancel = request(RemoteAction::Cancel {
        handle: handle.clone(),
    });
    let boot = EndpointBoot {
        id: "boot-one".into(),
        milliseconds: 150,
    };
    let expired_boot = EndpointBoot {
        milliseconds: 200,
        ..boot.clone()
    };
    let other_boot = EndpointBoot {
        id: "boot-two".into(),
        ..boot.clone()
    };
    let overflow_boot = EndpointBoot {
        milliseconds: u64::MAX,
        ..boot.clone()
    };
    let different_permit = StartPermit {
        expires_boot_ms: 199,
        ..permit.clone()
    };
    let other_permit = StartPermit {
        boot_id: "boot-two".into(),
        ..permit.clone()
    };
    let missing_permit: io::Result<StartPermit> = Err(io::Error::from(io::ErrorKind::NotFound));
    let corrupt_permit: io::Result<StartPermit> = Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "fixture corrupt permit",
    ));
    let denied_permit: io::Result<StartPermit> =
        Err(io::Error::from(io::ErrorKind::PermissionDenied));
    let saved_permit = Ok(permit.clone());
    let saved_different_permit = Ok(different_permit.clone());
    let changed_boot_start = request(RemoteAction::Start {
        handle: handle.clone(),
        permit: other_permit,
    });
    let origin = RemoteOrigin {
        handle: handle.clone(),
        config: config.clone(),
    };
    let mut conflicting_origin = origin.clone();
    conflicting_origin.handle.controller_payload_hash = "0".repeat(64);
    let mut bad_route = status.clone();
    bad_route.executor_ref = "another-executor".into();
    let mut bad_digest = bad_route.clone();
    bad_digest.request_id = "INVALID".into();
    let mut no_deadline = command();
    no_deadline.deadline_unix_ms = None;
    let missing_deadline = request(RemoteAction::Prepare {
        controller_payload_hash: "c".repeat(64),
        command: no_deadline,
    });
    let mut seeded_handle = handle.clone();
    seeded_handle.nonce = "sampled-nonce".into();
    seeded_handle.deadline_boot_ms = 1_150;
    let cases = [
        (
            "prepare proves capability",
            None,
            &prepare,
            EndpointObservation::Route,
            Ok(CheckCapability),
        ),
        (
            "start proves capability",
            None,
            &start,
            EndpointObservation::Route,
            Ok(CheckCapability),
        ),
        (
            "status opens store",
            None,
            &status,
            EndpointObservation::Route,
            Ok(OpenStore),
        ),
        (
            "route binding",
            None,
            &bad_route,
            EndpointObservation::Route,
            Err("remote_route_identity_mismatch"),
        ),
        (
            "digest before route",
            None,
            &bad_digest,
            EndpointObservation::Route,
            Err("remote_digest_invalid"),
        ),
        (
            "deadline required before cwd",
            None,
            &missing_deadline,
            EndpointObservation::PrepareRequest,
            Err("remote_deadline_required"),
        ),
        (
            "canonical cwd",
            None,
            &prepare,
            EndpointObservation::PrepareCwd(Path::new("/fixture")),
            Ok(ReadPrepareRecord),
        ),
        (
            "alias cwd rejected",
            None,
            &prepare,
            EndpointObservation::PrepareCwd(Path::new("/alias")),
            Err("remote_cwd_not_canonical"),
        ),
        (
            "new preparation observes wall clock",
            None,
            &prepare,
            EndpointObservation::PrepareRecord { exists: false },
            Ok(ObserveWallClock),
        ),
        (
            "maximum horizon inclusive",
            Some(1_000),
            &prepare,
            EndpointObservation::PrepareRecord { exists: false },
            Ok(PrepareLocal),
        ),
        (
            "horizon exceeds policy",
            Some(999),
            &prepare,
            EndpointObservation::PrepareRecord { exists: false },
            Err("remote_deadline_outside_policy"),
        ),
        (
            "deadline equality rejected",
            Some(2_000),
            &prepare,
            EndpointObservation::PrepareRecord { exists: false },
            Err("remote_deadline_outside_policy"),
        ),
        (
            "past deadline rejected",
            Some(2_001),
            &prepare,
            EndpointObservation::PrepareRecord { exists: false },
            Err("remote_deadline_outside_policy"),
        ),
        (
            "existing preparation avoids clock",
            None,
            &prepare,
            EndpointObservation::PrepareRecord { exists: true },
            Ok(PrepareLocal),
        ),
        (
            "existing preparation survives expiry",
            Some(9_000),
            &prepare,
            EndpointObservation::PrepareRecord { exists: true },
            Ok(PrepareLocal),
        ),
        (
            "matching origin reused without clock",
            None,
            &prepare,
            EndpointObservation::PrepareOrigin {
                saved: Some(&origin),
                state: &ExecutionState::Prepared,
                launch_marker: None,
            },
            Ok(Reuse(handle.clone())),
        ),
        (
            "matching origin reused after expiry",
            Some(9_000),
            &prepare,
            EndpointObservation::PrepareOrigin {
                saved: Some(&origin),
                state: &ExecutionState::Prepared,
                launch_marker: None,
            },
            Ok(Reuse(handle.clone())),
        ),
        (
            "origin conflict",
            None,
            &prepare,
            EndpointObservation::PrepareOrigin {
                saved: Some(&conflicting_origin),
                state: &ExecutionState::Prepared,
                launch_marker: None,
            },
            Err("remote_prepare_idempotency_conflict"),
        ),
        (
            "state rejected before marker read",
            None,
            &prepare,
            EndpointObservation::PrepareOrigin {
                saved: None,
                state: &ExecutionState::Running,
                launch_marker: None,
            },
            Err("remote_origin_missing_after_admission"),
        ),
        (
            "prepared state observes launch marker",
            None,
            &prepare,
            EndpointObservation::PrepareOrigin {
                saved: None,
                state: &ExecutionState::Prepared,
                launch_marker: None,
            },
            Ok(ObserveLaunchMarker),
        ),
        (
            "launch marker blocks new origin",
            None,
            &prepare,
            EndpointObservation::PrepareOrigin {
                saved: None,
                state: &ExecutionState::Prepared,
                launch_marker: Some(true),
            },
            Err("remote_origin_missing_after_admission"),
        ),
        (
            "new origin needs fresh wall sample",
            None,
            &prepare,
            EndpointObservation::PrepareOrigin {
                saved: None,
                state: &ExecutionState::Prepared,
                launch_marker: Some(false),
            },
            Ok(ObserveWallClock),
        ),
        (
            "new origin does not renew expired deadline",
            Some(2_000),
            &prepare,
            EndpointObservation::PrepareOrigin {
                saved: None,
                state: &ExecutionState::Prepared,
                launch_marker: Some(false),
            },
            Err("remote_deadline_outside_policy"),
        ),
        (
            "new origin samples seed after policy",
            Some(1_000),
            &prepare,
            EndpointObservation::PrepareOrigin {
                saved: None,
                state: &ExecutionState::Prepared,
                launch_marker: Some(false),
            },
            Ok(ObserveOriginSeed {
                remaining_ms: 1_000,
            }),
        ),
        (
            "sampled seed constructs durable handle",
            None,
            &prepare,
            EndpointObservation::PrepareSeed {
                execution_ref: "exec-fixture",
                command_hash: &handle.command_hash,
                remaining_ms: 1_000,
                nonce: "sampled-nonce",
                boot: &boot,
            },
            Ok(PersistOrigin(seeded_handle)),
        ),
        (
            "boot deadline overflow",
            None,
            &prepare,
            EndpointObservation::PrepareSeed {
                execution_ref: "exec-fixture",
                command_hash: &handle.command_hash,
                remaining_ms: 1_000,
                nonce: "sampled-nonce",
                boot: &overflow_boot,
            },
            Err("remote_deadline_overflow"),
        ),
        (
            "missing start permit observes boot",
            None,
            &start,
            EndpointObservation::StartPermit {
                saved: &missing_permit,
                boot: None,
            },
            Ok(ObserveBoot),
        ),
        (
            "valid new start persists before launch",
            None,
            &start,
            EndpointObservation::StartPermit {
                saved: &missing_permit,
                boot: Some(&boot),
            },
            Ok(PersistPermitAndLaunch),
        ),
        (
            "start expiry boundary",
            None,
            &start,
            EndpointObservation::StartPermit {
                saved: &missing_permit,
                boot: Some(&expired_boot),
            },
            Err("remote_start_permit_expired"),
        ),
        (
            "permit validation before handle boot",
            None,
            &start,
            EndpointObservation::StartPermit {
                saved: &missing_permit,
                boot: Some(&other_boot),
            },
            Err("remote_start_permit_expired"),
        ),
        (
            "handle boot mismatch after valid permit",
            None,
            &changed_boot_start,
            EndpointObservation::StartPermit {
                saved: &missing_permit,
                boot: Some(&other_boot),
            },
            Err("remote_boot_changed"),
        ),
        (
            "same permit needs no clock",
            None,
            &start,
            EndpointObservation::StartPermit {
                saved: &saved_permit,
                boot: None,
            },
            Ok(Reuse(handle.clone())),
        ),
        (
            "same permit survives expiry",
            None,
            &start,
            EndpointObservation::StartPermit {
                saved: &saved_permit,
                boot: Some(&expired_boot),
            },
            Ok(Reuse(handle.clone())),
        ),
        (
            "different permit never launches",
            None,
            &start,
            EndpointObservation::StartPermit {
                saved: &saved_different_permit,
                boot: None,
            },
            Err("remote_start_already_attempted"),
        ),
        (
            "corrupt start permit propagates read error",
            None,
            &start,
            EndpointObservation::StartPermit {
                saved: &corrupt_permit,
                boot: None,
            },
            Ok(PropagatePermitReadError),
        ),
        (
            "unreadable start permit propagates read error",
            None,
            &start,
            EndpointObservation::StartPermit {
                saved: &denied_permit,
                boot: None,
            },
            Ok(PropagatePermitReadError),
        ),
        (
            "start read error precedes expiry",
            None,
            &start,
            EndpointObservation::StartPermit {
                saved: &corrupt_permit,
                boot: Some(&expired_boot),
            },
            Ok(PropagatePermitReadError),
        ),
        (
            "corrupt reconcile permit still reconciles",
            None,
            &reconcile,
            EndpointObservation::ReconcilePermit {
                saved: &corrupt_permit,
                boot: None,
            },
            Ok(ReadReconcile),
        ),
        (
            "unreadable reconcile permit still reconciles",
            None,
            &reconcile,
            EndpointObservation::ReconcilePermit {
                saved: &denied_permit,
                boot: None,
            },
            Ok(ReadReconcile),
        ),
        (
            "reconcile read error does not cancel expired permit",
            None,
            &reconcile,
            EndpointObservation::ReconcilePermit {
                saved: &corrupt_permit,
                boot: Some(&expired_boot),
            },
            Ok(ReadReconcile),
        ),
        (
            "ordinary response status",
            None,
            &start,
            EndpointObservation::Snapshot,
            Ok(ReadStatus),
        ),
        (
            "reconcile reads optional permit",
            None,
            &reconcile,
            EndpointObservation::Snapshot,
            Ok(ObserveReconcilePermit),
        ),
        (
            "missing reconcile permit still reconciles",
            None,
            &reconcile,
            EndpointObservation::ReconcilePermit {
                saved: &missing_permit,
                boot: None,
            },
            Ok(ReadReconcile),
        ),
        (
            "reconcile samples boot only with permit",
            None,
            &reconcile,
            EndpointObservation::ReconcilePermit {
                saved: &saved_permit,
                boot: None,
            },
            Ok(ObserveBoot),
        ),
        (
            "valid permit reconciles",
            None,
            &reconcile,
            EndpointObservation::ReconcilePermit {
                saved: &saved_permit,
                boot: Some(&boot),
            },
            Ok(ReadReconcile),
        ),
        (
            "expired permit cancels only unlaunched",
            None,
            &reconcile,
            EndpointObservation::ReconcilePermit {
                saved: &saved_permit,
                boot: Some(&expired_boot),
            },
            Ok(CancelUnlaunchedAndReconcile),
        ),
        (
            "reboot cancels only unlaunched",
            None,
            &reconcile,
            EndpointObservation::ReconcilePermit {
                saved: &saved_permit,
                boot: Some(&other_boot),
            },
            Ok(CancelUnlaunchedAndReconcile),
        ),
        (
            "cancel proven unlaunched uses status",
            None,
            &cancel,
            EndpointObservation::Cancellation { not_proven: false },
            Ok(ReadStatus),
        ),
        (
            "cancel admitted uses ordinary cancel",
            None,
            &cancel,
            EndpointObservation::Cancellation { not_proven: true },
            Ok(CancelAndStatus),
        ),
    ];
    for (name, now_ms, request, observed, expected) in cases {
        let actual = endpoint_transition(
            now_ms,
            request,
            EndpointFacts {
                config: &config,
                config_hash: &config_hash,
                observed,
            },
        );
        match expected {
            Ok(value) => assert_eq!(actual.unwrap(), value, "{name}"),
            Err(reason) => {
                let error = actual.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{name}");
                assert_eq!(error.to_string(), reason, "{name}");
            }
        }
    }
}
