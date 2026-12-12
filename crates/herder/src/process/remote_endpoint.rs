use super::{
    remote::*,
    storage::{atomic_json, lock, read_json},
    *,
};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoteOrigin {
    pub handle: RemoteHandle,
    pub config: RemoteEndpointConfig,
}

pub(crate) fn origin(
    store: &ExecutionStore,
    record: &ExecutionRecord,
) -> io::Result<Option<RemoteOrigin>> {
    let path = store
        .execution_directory(&record.execution_ref)?
        .join("remote-origin.json");
    let v: RemoteOrigin = match read_json(&path) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if v.handle.execution_ref != record.execution_ref
        || v.handle.command_hash != record.payload_hash
        || v.handle.worker_sha256 != v.config.worker_sha256
        || v.handle.executor_node_ref != record.node_ref
        || v.handle.executor_node_ref != v.config.node_ref
        || v.handle.controller_node_ref != v.config.controller_node_ref
        || v.handle.executor_ref != v.config.executor_ref
        || v.handle.root_device != v.config.root_device
        || v.handle.root_inode != v.config.root_inode
        || record.request.deadline() != Some(v.handle.deadline_unix_ms)
        || !matches!(record.request, ExecutionRequest::Start(_))
    {
        return Err(invalid("remote_origin_identity_mismatch"));
    }
    Ok(Some(v))
}

/// Internal bounded endpoint. This creates/observes executions, never claims.
pub fn remote_endpoint(
    config_path: &Path,
    config_hash: &str,
    request_bytes: &[u8],
) -> io::Result<RemoteResponse> {
    if request_bytes.len() > 65_536 {
        return Err(invalid("remote_request_limit"));
    }
    let config = RemoteEndpointConfig::load(config_path, config_hash)?;
    let request: RemoteRequest =
        serde_json::from_slice(request_bytes).map_err(|_| invalid("remote_request_invalid"))?;
    execute(&config, config_hash, &request)
}

#[derive(Debug, Clone)]
struct EndpointBoot {
    id: String,
    milliseconds: u64,
}

enum EndpointObservation<'a> {
    Route,
    PrepareRequest,
    PrepareCwd(&'a Path),
    PrepareRecord {
        exists: bool,
    },
    PrepareOrigin {
        saved: Option<&'a RemoteOrigin>,
        state: &'a ExecutionState,
        launch_marker: Option<bool>,
    },
    PrepareSeed {
        execution_ref: &'a str,
        command_hash: &'a str,
        remaining_ms: u64,
        nonce: &'a str,
        boot: &'a EndpointBoot,
    },
    StartPermit {
        saved: &'a io::Result<StartPermit>,
        boot: Option<&'a EndpointBoot>,
    },
    Snapshot,
    ReconcilePermit {
        saved: &'a io::Result<StartPermit>,
        boot: Option<&'a EndpointBoot>,
    },
    Cancellation {
        not_proven: bool,
    },
}

struct EndpointFacts<'a> {
    config: &'a RemoteEndpointConfig,
    config_hash: &'a str,
    observed: EndpointObservation<'a>,
}

#[derive(Debug, PartialEq, Eq)]
enum EndpointDecision {
    CheckCapability,
    OpenStore,
    PrepareIdentity { execution_ref: String },
    ReadPrepareRecord,
    ObserveWallClock,
    PrepareLocal,
    ObserveLaunchMarker,
    ObserveOriginSeed { remaining_ms: u64 },
    PersistOrigin(RemoteHandle),
    Reuse(RemoteHandle),
    ObserveBoot,
    PropagatePermitReadError,
    PersistPermitAndLaunch,
    ReadStatus,
    ObserveReconcilePermit,
    ReadReconcile,
    CancelUnlaunchedAndReconcile,
    CancelAndStatus,
}

/// Decide from observations already collected at the endpoint boundary.
/// Wall time and boot time remain distinct, and absent observations request
/// only the next effect so idempotent reads do not acquire fresh authority.
fn endpoint_transition(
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

fn prepare_remaining_ms(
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

fn prepare_endpoint(
    store: &ExecutionStore,
    config: &RemoteEndpointConfig,
    config_hash: &str,
    request: &RemoteRequest,
) -> io::Result<RemoteHandle> {
    let RemoteAction::Prepare { command, .. } = &request.operation else {
        return Err(invalid("remote_endpoint_observation_mismatch"));
    };
    let decide = |now, observed| {
        endpoint_transition(
            now,
            request,
            EndpointFacts {
                config,
                config_hash,
                observed,
            },
        )
    };
    let EndpointDecision::PrepareIdentity { execution_ref } =
        decide(None, EndpointObservation::PrepareRequest)?
    else {
        unreachable!("prepare identity decision")
    };
    let dir = store.execution_directory(&execution_ref)?;
    let canonical = command.cwd.canonicalize()?;
    match decide(None, EndpointObservation::PrepareCwd(&canonical))? {
        EndpointDecision::ReadPrepareRecord => {}
        _ => unreachable!("prepare cwd decision"),
    }
    let exists = dir.join("record.json").exists();
    let mut now = None;
    loop {
        match decide(now, EndpointObservation::PrepareRecord { exists })? {
            EndpointDecision::ObserveWallClock => now = Some(unix_millis()?),
            EndpointDecision::PrepareLocal => break,
            _ => unreachable!("prepare record decision"),
        }
    }
    let record = store.prepare_start(command.clone())?;
    let _guard = lock(&dir.join("remote-control.lock"), true)?.expect("blocking lock");
    let path = dir.join("remote-origin.json");
    let saved = origin(store, &record)?;
    let mut launch_marker = None;
    // This is a separate observation after prepare_start and acquisition of the
    // control lock; a new origin cannot reuse the earlier admission clock.
    let mut now = None;
    loop {
        match decide(
            now,
            EndpointObservation::PrepareOrigin {
                saved: saved.as_ref(),
                state: &record.state,
                launch_marker,
            },
        )? {
            EndpointDecision::Reuse(handle) => return Ok(handle),
            EndpointDecision::ObserveLaunchMarker => {
                launch_marker = Some(dir.join("launch.json").exists());
            }
            EndpointDecision::ObserveWallClock => now = Some(unix_millis()?),
            EndpointDecision::ObserveOriginSeed { remaining_ms } => {
                let nonce = random_id()?;
                let boot = observe_endpoint_boot(config)?;
                let EndpointDecision::PersistOrigin(handle) = decide(
                    None,
                    EndpointObservation::PrepareSeed {
                        execution_ref: &execution_ref,
                        command_hash: &record.payload_hash,
                        remaining_ms,
                        nonce: &nonce,
                        boot: &boot,
                    },
                )?
                else {
                    unreachable!("prepare seed decision")
                };
                atomic_json(
                    &path,
                    &RemoteOrigin {
                        handle: handle.clone(),
                        config: config.clone(),
                    },
                )?;
                crate::application::process_evidence::capture_source(store, &record)?;
                return Ok(handle);
            }
            _ => unreachable!("prepare origin decision"),
        }
    }
}

fn observe_endpoint_boot(config: &RemoteEndpointConfig) -> io::Result<EndpointBoot> {
    let id = capture_process(std::process::id(), &config.node_ref)?.boot_id;
    let milliseconds = super::remote_deadline::boot_millis()?;
    Ok(EndpointBoot { id, milliseconds })
}

fn start_endpoint_with(
    store: &ExecutionStore,
    config: &RemoteEndpointConfig,
    config_hash: &str,
    request: &RemoteRequest,
    observe_boot: impl FnOnce() -> io::Result<EndpointBoot>,
    launch: impl FnOnce() -> io::Result<()>,
) -> io::Result<RemoteHandle> {
    let RemoteAction::Start { handle, permit } = &request.operation else {
        return Err(invalid("remote_endpoint_observation_mismatch"));
    };
    let dir = store.execution_directory(&handle.execution_ref)?;
    let _gate = lock(&dir.join("remote-control.lock"), true)?.expect("blocking lock");
    verify_handle(store, config, handle)?;
    let marker = dir.join("remote-start-permit.json");
    let saved = read_json::<StartPermit>(&marker);
    let mut boot = None;
    let mut observe_boot = Some(observe_boot);
    loop {
        let decision = endpoint_transition(
            None,
            request,
            EndpointFacts {
                config,
                config_hash,
                observed: EndpointObservation::StartPermit {
                    saved: &saved,
                    boot: boot.as_ref(),
                },
            },
        )?;
        match decision {
            EndpointDecision::Reuse(handle) => return Ok(handle),
            EndpointDecision::ObserveBoot => {
                boot = Some(observe_boot.take().expect("boot is observed only once")()?);
            }
            EndpointDecision::PropagatePermitReadError => {
                return Err(saved.expect_err("permit read error decision"));
            }
            EndpointDecision::PersistPermitAndLaunch => {
                // A failed or unacknowledged launch retains this marker. A
                // subsequent request may observe it, never repeat the launch.
                atomic_json(&marker, permit)?;
                launch()?;
                return Ok(handle.clone());
            }
            _ => unreachable!("start permit decision"),
        }
    }
}

fn endpoint_snapshot(
    store: &ExecutionStore,
    config: &RemoteEndpointConfig,
    config_hash: &str,
    request: &RemoteRequest,
    handle: &RemoteHandle,
) -> io::Result<ExecutionSnapshot> {
    let decide = |observed| {
        endpoint_transition(
            None,
            request,
            EndpointFacts {
                config,
                config_hash,
                observed,
            },
        )
    };
    match decide(EndpointObservation::Snapshot)? {
        EndpointDecision::ReadStatus => store.status(&handle.execution_ref),
        EndpointDecision::ObserveReconcilePermit => {
            let path = store
                .execution_directory(&handle.execution_ref)?
                .join("remote-start-permit.json");
            // The rule preserves reconcile's tolerance of every read error,
            // while start propagates errors other than NotFound.
            let saved = read_json::<StartPermit>(&path);
            let mut boot = None;
            loop {
                match endpoint_transition(
                    None,
                    request,
                    EndpointFacts {
                        config,
                        config_hash,
                        observed: EndpointObservation::ReconcilePermit {
                            saved: &saved,
                            boot: boot.as_ref(),
                        },
                    },
                )? {
                    EndpointDecision::ObserveBoot => boot = Some(observe_endpoint_boot(config)?),
                    EndpointDecision::ReadReconcile => {
                        return store.reconcile(&handle.execution_ref);
                    }
                    EndpointDecision::CancelUnlaunchedAndReconcile => {
                        let _ = store.try_cancel_unlaunched(&handle.execution_ref)?;
                        return store.reconcile(&handle.execution_ref);
                    }
                    _ => unreachable!("reconcile permit decision"),
                }
            }
        }
        _ => unreachable!("snapshot decision"),
    }
}

fn execute(
    config: &RemoteEndpointConfig,
    config_hash: &str,
    request: &RemoteRequest,
) -> io::Result<RemoteResponse> {
    match endpoint_transition(
        None,
        request,
        EndpointFacts {
            config,
            config_hash,
            observed: EndpointObservation::Route,
        },
    )? {
        EndpointDecision::CheckCapability => super::remote_deadline::check_capability(config)?,
        EndpointDecision::OpenStore => {}
        _ => unreachable!("route decision"),
    }
    let store = ExecutionStore::from_existing_root(&config.execution_root)?;
    let handle = match &request.operation {
        RemoteAction::Prepare { .. } => prepare_endpoint(&store, config, config_hash, request)?,
        RemoteAction::Start { handle, .. } => start_endpoint_with(
            &store,
            config,
            config_hash,
            request,
            || observe_endpoint_boot(config),
            || {
                store
                    .launch_prepared_with_backend(
                        &handle.execution_ref,
                        &config.worker,
                        WorkerBackend::SystemdUser,
                    )
                    .map(|_| ())
            },
        )?,
        RemoteAction::Cancel { handle } => {
            verify_handle(&store, config, handle)?;
            let cancellation = store.try_cancel_unlaunched(&handle.execution_ref)?;
            let decision = endpoint_transition(
                None,
                request,
                EndpointFacts {
                    config,
                    config_hash,
                    observed: EndpointObservation::Cancellation {
                        not_proven: matches!(cancellation, UnlaunchedCancellation::NotProven(_)),
                    },
                },
            )?;
            match decision {
                EndpointDecision::CancelAndStatus => {
                    store.cancel(&handle.execution_ref)?;
                }
                EndpointDecision::ReadStatus => {}
                _ => unreachable!("cancellation decision"),
            }
            handle.clone()
        }
        RemoteAction::Status { handle } | RemoteAction::Reconcile { handle } => {
            verify_handle(&store, config, handle)?;
            handle.clone()
        }
    };
    let snapshot = endpoint_snapshot(&store, config, config_hash, request, &handle)?;
    let source = crate::application::process_evidence::capture_source(&store, &snapshot.record)?;
    Ok(RemoteResponse {
        version: REMOTE_VERSION,
        request_id: request.request_id.clone(),
        controller_node_ref: config.controller_node_ref.clone(),
        executor_node_ref: config.node_ref.clone(),
        executor_ref: config.executor_ref.clone(),
        observation: RemoteObservation {
            handle,
            observed_boot_id: capture_process(std::process::id(), &config.node_ref)?.boot_id,
            observed_boot_ms: super::remote_deadline::boot_millis()?,
            snapshot,
            source,
        },
    })
}

fn verify_handle(
    store: &ExecutionStore,
    config: &RemoteEndpointConfig,
    handle: &RemoteHandle,
) -> io::Result<()> {
    let record = store.load_record(&handle.execution_ref)?;
    let saved = origin(store, &record)?.ok_or_else(|| invalid("remote_origin_missing"))?;
    if saved.handle != *handle || saved.config != *config {
        return Err(invalid("remote_handle_mismatch"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn config() -> RemoteEndpointConfig {
        RemoteEndpointConfig {
            version: REMOTE_VERSION,
            controller_node_ref: "controller-node".into(),
            executor_ref: "fixture-executor".into(),
            node_ref: "executor-node".into(),
            worker: PathBuf::from("/bin/true"),
            worker_sha256: "b".repeat(64),
            execution_root: PathBuf::from("/fixture/store"),
            root_device: 7,
            root_inode: 11,
            max_runtime_ms: 1_000,
            deadline_capability: RemoteDeadlineCapability::LinuxBootWatchdogV1,
        }
    }

    fn command() -> StartRequest {
        StartRequest {
            principal_ref: "principal".into(),
            session_ref: "session".into(),
            request_key: "request".into(),
            argv: vec!["/bin/true".into()],
            cwd: PathBuf::from("/fixture"),
            deadline_unix_ms: Some(2_000),
            stop_grace_ms: 100,
            scratch: None,
            io: None,
        }
    }

    fn handle(config: &RemoteEndpointConfig) -> RemoteHandle {
        RemoteHandle {
            version: REMOTE_VERSION,
            controller_node_ref: config.controller_node_ref.clone(),
            executor_node_ref: config.node_ref.clone(),
            executor_ref: config.executor_ref.clone(),
            execution_ref: "exec-fixture".into(),
            controller_payload_hash: "c".repeat(64),
            command_hash: "f".repeat(64),
            nonce: "e".repeat(64),
            worker_sha256: config.worker_sha256.clone(),
            endpoint_config_sha256: "d".repeat(64),
            root_device: config.root_device,
            root_inode: config.root_inode,
            boot_id: "boot-one".into(),
            deadline_boot_ms: 5_000,
            deadline_unix_ms: 2_000,
        }
    }

    fn request(operation: RemoteAction) -> RemoteRequest {
        RemoteRequest {
            version: REMOTE_VERSION,
            request_id: "a".repeat(64),
            controller_node_ref: "controller-node".into(),
            executor_node_ref: "executor-node".into(),
            executor_ref: "fixture-executor".into(),
            operation,
        }
    }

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

    #[cfg(target_os = "linux")]
    #[test]
    fn persisted_start_permit_survives_lost_ack_without_relaunch() {
        use std::{cell::Cell, os::unix::fs::MetadataExt};
        let root = tempfile::tempdir().unwrap();
        let store = ExecutionStore::open(root.path().join("store"), "executor-node").unwrap();
        let mut config = config();
        config.execution_root = store.root().to_path_buf();
        let metadata = std::fs::metadata(store.root()).unwrap();
        config.root_device = metadata.dev();
        config.root_inode = metadata.ino();
        config.max_runtime_ms = 60_000;
        let config_hash = "d".repeat(64);
        let mut command = command();
        command.cwd = root.path().canonicalize().unwrap();
        command.deadline_unix_ms = Some(unix_millis().unwrap() + 60_000);
        let record = store.prepare_start(command).unwrap();
        let boot = EndpointBoot {
            id: "boot-one".into(),
            milliseconds: 1_000,
        };
        let boot_ms = boot.milliseconds;
        let mut handle = handle(&config);
        handle.execution_ref = record.execution_ref.clone();
        handle.command_hash = record.payload_hash.clone();
        handle.boot_id = boot.id.clone();
        handle.deadline_unix_ms = record.request.deadline().unwrap();
        handle.deadline_boot_ms = boot_ms + 60_000;
        let dir = store.execution_directory(&handle.execution_ref).unwrap();
        atomic_json(
            &dir.join("remote-origin.json"),
            &RemoteOrigin {
                handle: handle.clone(),
                config: config.clone(),
            },
        )
        .unwrap();
        let permit = StartPermit {
            boot_id: boot.id.clone(),
            observed_boot_ms: boot_ms,
            expires_boot_ms: boot_ms + MAX_PERMIT_MS,
        };
        let start = request(RemoteAction::Start {
            handle: handle.clone(),
            permit: permit.clone(),
        });
        let marker = dir.join("remote-start-permit.json");
        let launches = Cell::new(0);
        let failed = start_endpoint_with(
            &store,
            &config,
            &config_hash,
            &start,
            || Ok(boot.clone()),
            || {
                // This effect cannot run until the exact permit is durable.
                assert_eq!(read_json::<StartPermit>(&marker).unwrap(), permit);
                launches.set(launches.get() + 1);
                Err(io::Error::other("fixture lost ACK"))
            },
        );
        assert_eq!(failed.unwrap_err().to_string(), "fixture lost ACK");
        assert_eq!(launches.get(), 1);
        let persisted = std::fs::read(&marker).unwrap();
        drop(store);
        let reopened = ExecutionStore::from_existing_root(&config.execution_root).unwrap();
        let reused = start_endpoint_with(
            &reopened,
            &config,
            &config_hash,
            &start,
            || panic!("saved permit must not observe boot"),
            || {
                launches.set(launches.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(reused, handle);
        let different = request(RemoteAction::Start {
            handle,
            permit: StartPermit {
                expires_boot_ms: permit.expires_boot_ms - 1,
                ..permit
            },
        });
        let rejected = start_endpoint_with(
            &reopened,
            &config,
            &config_hash,
            &different,
            || panic!("conflicting permit must not observe boot"),
            || {
                launches.set(launches.get() + 1);
                Ok(())
            },
        );
        assert_eq!(
            rejected.unwrap_err().to_string(),
            "remote_start_already_attempted"
        );
        assert_eq!(launches.get(), 1);
        assert_eq!(std::fs::read(&marker).unwrap(), persisted);
    }
}
