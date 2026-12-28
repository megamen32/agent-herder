use super::types::*;
use crate::process::{remote::*, *};
use std::io;

/// Decide from observations already collected at the endpoint boundary.
/// Wall time and boot time remain distinct, and absent observations request
/// only the next effect so idempotent reads do not acquire fresh authority.
pub(super) fn endpoint_transition(
    now_ms: Option<u64>,
    request: &RemoteRequest,
    facts: EndpointFacts<'_>,
) -> io::Result<EndpointDecision> {
    use EndpointDecision::*;
    let config = facts.config;
    match (&request.operation, facts.observed) {
        (_, EndpointObservation::Route) => {
            hash_string(&request.request_id)?;
            if request.version != REMOTE_VERSION
                || request.controller_node_ref != config.controller_node_ref
                || request.executor_node_ref != config.node_ref
                || request.executor_ref != config.executor_ref
            {
                return Err(invalid("remote_route_identity_mismatch"));
            }
            Ok(
                if matches!(
                    request.operation,
                    RemoteAction::Prepare { .. } | RemoteAction::Start { .. }
                ) {
                    CheckCapability
                } else {
                    OpenStore
                },
            )
        }
        (
            RemoteAction::Prepare {
                controller_payload_hash,
                command,
            },
            EndpointObservation::PrepareRequest,
        ) => {
            hash_string(controller_payload_hash)?;
            command
                .deadline_unix_ms
                .ok_or_else(|| invalid("remote_deadline_required"))?;
            Ok(PrepareIdentity {
                execution_ref: execution_ref_for(
                    &command.principal_ref,
                    &command.session_ref,
                    &command.request_key,
                ),
            })
        }
        (RemoteAction::Prepare { command, .. }, EndpointObservation::PrepareCwd(canonical)) => {
            if canonical != command.cwd.as_path() {
                return Err(invalid("remote_cwd_not_canonical"));
            }
            Ok(ReadPrepareRecord)
        }
        (RemoteAction::Prepare { command, .. }, EndpointObservation::PrepareRecord { exists }) => {
            if exists {
                return Ok(PrepareLocal);
            }
            let Some(now) = now_ms else {
                return Ok(ObserveWallClock);
            };
            prepare_remaining_ms(command, config, now)?;
            Ok(PrepareLocal)
        }
        (
            RemoteAction::Prepare {
                controller_payload_hash,
                command,
            },
            EndpointObservation::PrepareOrigin {
                saved,
                state,
                launch_marker,
            },
        ) => {
            if let Some(saved) = saved {
                if saved.handle.controller_payload_hash != *controller_payload_hash
                    || saved.config != *config
                    || saved.handle.endpoint_config_sha256 != facts.config_hash
                {
                    return Err(invalid("remote_prepare_idempotency_conflict"));
                }
                return Ok(Reuse(saved.handle.clone()));
            }
            if *state != ExecutionState::Prepared {
                return Err(invalid("remote_origin_missing_after_admission"));
            }
            match launch_marker {
                None => return Ok(ObserveLaunchMarker),
                Some(true) => return Err(invalid("remote_origin_missing_after_admission")),
                Some(false) => {}
            }
            let Some(now) = now_ms else {
                return Ok(ObserveWallClock);
            };
            Ok(ObserveOriginSeed {
                remaining_ms: prepare_remaining_ms(command, config, now)?,
            })
        }
        (
            RemoteAction::Prepare {
                controller_payload_hash,
                command,
            },
            EndpointObservation::PrepareSeed {
                execution_ref,
                command_hash,
                remaining_ms,
                nonce,
                boot,
            },
        ) => Ok(PersistOrigin(RemoteHandle {
            version: REMOTE_VERSION,
            controller_node_ref: config.controller_node_ref.clone(),
            executor_node_ref: config.node_ref.clone(),
            executor_ref: config.executor_ref.clone(),
            execution_ref: execution_ref.into(),
            controller_payload_hash: controller_payload_hash.clone(),
            command_hash: command_hash.into(),
            nonce: nonce.into(),
            worker_sha256: config.worker_sha256.clone(),
            endpoint_config_sha256: facts.config_hash.into(),
            root_device: config.root_device,
            root_inode: config.root_inode,
            boot_id: boot.id.clone(),
            deadline_boot_ms: boot
                .milliseconds
                .checked_add(remaining_ms)
                .ok_or_else(|| invalid("remote_deadline_overflow"))?,
            deadline_unix_ms: command
                .deadline_unix_ms
                .ok_or_else(|| invalid("remote_deadline_required"))?,
        })),
        (
            RemoteAction::Start { handle, permit },
            EndpointObservation::StartPermit { saved, boot },
        ) => {
            match saved {
                Ok(previous) => {
                    if previous != permit {
                        return Err(invalid("remote_start_already_attempted"));
                    }
                    return Ok(Reuse(handle.clone()));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Ok(PropagatePermitReadError),
            }
            let Some(boot) = boot else {
                return Ok(ObserveBoot);
            };
            permit.validate(&boot.id, boot.milliseconds, handle.deadline_boot_ms)?;
            if boot.id != handle.boot_id {
                return Err(invalid("remote_boot_changed"));
            }
            Ok(PersistPermitAndLaunch)
        }
        (_, EndpointObservation::Snapshot) => Ok(
            if matches!(request.operation, RemoteAction::Reconcile { .. }) {
                ObserveReconcilePermit
            } else {
                ReadStatus
            },
        ),
        (
            RemoteAction::Reconcile { handle },
            EndpointObservation::ReconcilePermit { saved, boot },
        ) => {
            let Ok(permit) = saved else {
                return Ok(ReadReconcile);
            };
            let Some(boot) = boot else {
                return Ok(ObserveBoot);
            };
            Ok(
                if permit
                    .validate(&boot.id, boot.milliseconds, handle.deadline_boot_ms)
                    .is_err()
                {
                    CancelUnlaunchedAndReconcile
                } else {
                    ReadReconcile
                },
            )
        }
        (RemoteAction::Cancel { .. }, EndpointObservation::Cancellation { not_proven }) => {
            Ok(if not_proven {
                CancelAndStatus
            } else {
                ReadStatus
            })
        }
        _ => Err(invalid("remote_endpoint_observation_mismatch")),
    }
}

pub(super) fn prepare_remaining_ms(
    command: &StartRequest,
    config: &RemoteEndpointConfig,
    now: u64,
) -> io::Result<u64> {
    let deadline = command
        .deadline_unix_ms
        .ok_or_else(|| invalid("remote_deadline_required"))?;
    if deadline <= now || deadline - now > config.max_runtime_ms {
        return Err(invalid("remote_deadline_outside_policy"));
    }
    Ok(deadline - now)
}
