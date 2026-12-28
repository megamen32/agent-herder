use super::{decide::*, types::*};
use crate::process::{
    remote::*,
    storage::{atomic_json, lock, read_json},
    *,
};
use std::{io, path::Path};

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
    let milliseconds = crate::process::remote_deadline::boot_millis()?;
    Ok(EndpointBoot { id, milliseconds })
}
pub(super) fn start_endpoint_with(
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
        EndpointDecision::CheckCapability => {
            crate::process::remote_deadline::check_capability(config)?
        }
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
            observed_boot_ms: crate::process::remote_deadline::boot_millis()?,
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
