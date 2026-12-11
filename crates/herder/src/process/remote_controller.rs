use super::{
    remote::*,
    storage::{atomic_json, read_json},
    *,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const MAX_LIVE_PROOF_AGE: Duration = Duration::from_secs(2);

trait RemoteTransport {
    fn call(
        &mut self,
        executor: &RemoteExecutorConfig,
        request: &RemoteRequest,
    ) -> io::Result<RemoteResponse>;
}
struct FleetBridge;
impl RemoteTransport for FleetBridge {
    fn call(
        &mut self,
        executor: &RemoteExecutorConfig,
        request: &RemoteRequest,
    ) -> io::Result<RemoteResponse> {
        executor.verify_local_transport()?;
        let input = serde_json::to_vec(
            &serde_json::json!({"version":1,"transport":executor.transport,
            "worker":executor.worker,"endpoint_config":executor.endpoint_config,
            "endpoint_config_sha256":executor.endpoint_config_sha256,"request":request}),
        )
        .map_err(io::Error::other)?;
        if input.len() > 65_536 {
            return Err(invalid("remote_request_limit"));
        }
        let mut command = Command::new(&executor.transport.node_binary);
        command.arg(&executor.transport.bridge).env_clear();
        let bytes = bounded_bridge_io(command, &input, Duration::from_secs(20))?;
        serde_json::from_slice(&bytes).map_err(|_| invalid("remote_response_invalid"))
    }
}

/// Pipe EOF is not a completion requirement: an unexpected descendant may
/// retain the descriptor. All reads/writes are nonblocking and bounded; every
/// early error owns and terminates the original child without a blocking join.
fn bounded_bridge_io(mut command: Command, input: &[u8], timeout: Duration) -> io::Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    struct OwnedChild(Option<std::process::Child>);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return;
                }
                let _ = child.kill();
                let _ = std::thread::Builder::new()
                    .name("herder-remote-bridge-reaper".into())
                    .spawn(move || {
                        let _ = child.wait();
                    });
            }
        }
    }
    fn nonblocking(fd: i32) -> io::Result<()> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    let mut child = OwnedChild(Some(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    ));
    let process = child.0.as_mut().expect("owned child");
    let mut stdin = process.stdin.take();
    let mut stdout = process
        .stdout
        .take()
        .ok_or_else(|| invalid("remote_transport_unavailable"))?;
    nonblocking(
        stdin
            .as_ref()
            .ok_or_else(|| invalid("remote_transport_unavailable"))?
            .as_raw_fd(),
    )?;
    nonblocking(stdout.as_raw_fd())?;
    let until = Instant::now() + timeout;
    let mut written = 0;
    let mut output = Vec::new();
    loop {
        if let Some(stream) = stdin.as_mut() {
            match stream.write(&input[written..]) {
                Ok(n) => written += n,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => return Err(invalid("remote_transport_unavailable")),
            }
            if written == input.len() {
                stdin = None;
            }
        }
        let mut buffer = [0u8; 8192];
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    output.extend_from_slice(&buffer[..n]);
                    if output.len() > 131_072 {
                        return Err(invalid("remote_response_limit"));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => return Err(invalid("remote_transport_unavailable")),
            }
        }
        if let Some(status) = process.try_wait()? {
            if !status.success() || written != input.len() {
                return Err(invalid("remote_transport_unavailable"));
            }
            // Drain bytes already available after exit, but do not wait for EOF.
            loop {
                match stdout.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        output.extend_from_slice(&buffer[..n]);
                        if output.len() > 131_072 {
                            return Err(invalid("remote_response_limit"));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => return Err(invalid("remote_transport_unavailable")),
                }
            }
            return Ok(output);
        }
        if Instant::now() >= until {
            return Err(invalid("remote_transport_timeout"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifiedObservation {
    request: RemoteRequest,
    response: RemoteResponse,
    received_at_unix_ms: u64,
    request_started_at_unix_ms: u64,
    round_trip_ms: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlState {
    version: u8,
    controller_node_ref: String,
    execution_ref: String,
    controller_payload_hash: String,
    handle: Option<RemoteHandle>,
    /// Saved before the only start RPC. Reconnect can never reset this bit.
    start_dispatched: bool,
    start_permit: Option<StartPermit>,
    observation: Option<VerifiedObservation>,
    terminal_observed_at_unix_ms: Option<u64>,
}
fn load_state(store: &ExecutionStore, record: &ExecutionRecord) -> io::Result<ControlState> {
    let state: ControlState = read_json(
        &store
            .execution_directory(&record.execution_ref)?
            .join("remote-control.json"),
    )?;
    if state.version != 1
        || state.controller_node_ref != record.node_ref
        || state.execution_ref != record.execution_ref
        || state.controller_payload_hash != record.payload_hash
        || state.start_dispatched != state.start_permit.is_some()
    {
        return Err(invalid("remote_controller_identity_mismatch"));
    }
    if let Some(observed) = &state.observation {
        observed
            .response
            .verify(&observed.request, record, state.handle.as_ref())?;
    }
    Ok(state)
}
fn save_state(
    store: &ExecutionStore,
    record: &ExecutionRecord,
    state: &ControlState,
) -> io::Result<()> {
    atomic_json(
        &store
            .execution_directory(&record.execution_ref)?
            .join("remote-control.json"),
        state,
    )
}
fn request(record: &ExecutionRecord, operation: RemoteAction) -> io::Result<RemoteRequest> {
    let ExecutionRequest::RemoteStart(spec) = &record.request else {
        return Err(invalid("remote_controller_request_mismatch"));
    };
    Ok(RemoteRequest {
        version: REMOTE_VERSION,
        request_id: random_id()?,
        controller_node_ref: record.node_ref.clone(),
        executor_node_ref: spec.executor.node_ref.clone(),
        executor_ref: spec.executor.executor_ref.clone(),
        operation,
    })
}
fn observe(
    transport: &mut dyn RemoteTransport,
    store: &ExecutionStore,
    record: &ExecutionRecord,
    state: &mut ControlState,
    operation: RemoteAction,
) -> io::Result<RemoteObservation> {
    let ExecutionRequest::RemoteStart(spec) = &record.request else {
        return Err(invalid("remote_controller_request_mismatch"));
    };
    let request = request(record, operation)?;
    let request_started_at_unix_ms = unix_millis()?;
    let sent = Instant::now();
    let response = transport.call(&spec.executor, &request)?;
    let elapsed = sent.elapsed();
    response.verify(&request, record, state.handle.as_ref())?;
    if response.observation.snapshot.confirmed_live && elapsed > MAX_LIVE_PROOF_AGE {
        return Err(invalid("remote_live_proof_too_old"));
    }
    if state.handle.is_none() {
        state.handle = Some(response.observation.handle.clone())
    }
    let observed = response.observation.clone();
    let now = unix_millis()?;
    state.observation = Some(VerifiedObservation {
        request,
        response,
        received_at_unix_ms: now,
        request_started_at_unix_ms,
        round_trip_ms: elapsed.as_millis().try_into().unwrap_or(u64::MAX),
    });
    if observed.snapshot.record.receipt.is_some() && state.terminal_observed_at_unix_ms.is_none() {
        state.terminal_observed_at_unix_ms = Some(now);
    }
    save_state(store, record, state)?;
    Ok(observed)
}

pub(crate) fn run(
    store: &ExecutionStore,
    mut record: ExecutionRecord,
    hooks: &mut dyn ExecutionHooks,
) -> io::Result<WorkerOutcome> {
    let mut transport = FleetBridge;
    let can_start = record.state == ExecutionState::Prepared;
    let mut state = match load_state(store, &record) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound && can_start => ControlState {
            version: 1,
            controller_node_ref: record.node_ref.clone(),
            execution_ref: record.execution_ref.clone(),
            controller_payload_hash: record.payload_hash.clone(),
            handle: None,
            start_dispatched: false,
            start_permit: None,
            observation: None,
            terminal_observed_at_unix_ms: None,
        },
        Err(e) => return Err(e),
    };
    save_state(store, &record, &state)?;
    record.worker = Some(capture_process(std::process::id(), store.node_ref())?);
    record.state = ExecutionState::Starting;
    record.heartbeat_at_unix_ms = None;
    // A remote PID is never placed into the controller's local process fields.
    record.process = None;
    record.tree_scope = None;
    record.observed_members.clear();
    store.save_record(&record)?;
    loop {
        match tick(
            store,
            &mut record,
            &mut state,
            hooks,
            &mut transport,
            can_start,
        ) {
            Ok(true) => return Ok(WorkerOutcome::Completed),
            Ok(false) => (),
            Err(_) => {
                // Network loss is neither termination nor permission to renew.
                record.state = ExecutionState::Unknown;
                record.heartbeat_at_unix_ms = None;
                record.observation_detail=Some("remote observation unavailable; no renewal or start replay; durable occupancy retained".into());
                store.save_record(&record)?;
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Facts are sampled only when the preceding decision requests that effect.
/// Keeping the stages explicit preserves terminal-before-cancel and the
/// durable Start marker before the single Start RPC.
enum RemoteTickFacts<'a> {
    Poll {
        record: &'a ExecutionRecord,
        handle: Option<&'a RemoteHandle>,
    },
    Observed {
        observed: &'a RemoteObservation,
        handle: Option<&'a RemoteHandle>,
    },
    Cancellation {
        observed: &'a RemoteObservation,
        handle: &'a RemoteHandle,
        requested: bool,
        can_start: bool,
        start_dispatched: bool,
    },
    Authorization {
        handle: &'a RemoteHandle,
        admitted: bool,
    },
    Permit {
        observed: &'a RemoteObservation,
        handle: &'a RemoteHandle,
        valid_for_ms: u64,
    },
    Renewal {
        handle: &'a RemoteHandle,
        admitted: bool,
    },
    Applied {
        observed: &'a RemoteObservation,
        authorization_denied: bool,
    },
    Clock {
        observed: &'a RemoteObservation,
        now_ms: u64,
    },
}

#[derive(Debug)]
enum RemoteTickDecision {
    Observe(RemoteAction),
    Finish(CompletionReceipt),
    ReadCancellation,
    Authorize,
    ReadPermitValidity,
    Renew,
    Cancel {
        handle: RemoteHandle,
        persist_request: bool,
        authorization_denied: bool,
    },
    Start {
        handle: RemoteHandle,
        permit: StartPermit,
    },
    ReadClock,
    Persist {
        started_at_unix_ms: Option<u64>,
        state: ExecutionState,
        heartbeat_at_unix_ms: Option<u64>,
        detail: &'static str,
    },
    Refuse(io::Error),
}

fn remote_tick_decision(facts: RemoteTickFacts<'_>) -> RemoteTickDecision {
    let unknown = |observed: &RemoteObservation| RemoteTickDecision::Persist {
        started_at_unix_ms: observed.snapshot.record.started_at_unix_ms,
        state: ExecutionState::Unknown,
        heartbeat_at_unix_ms: None,
        detail: "remote execution is not proven live; no command replay and no lease renewal",
    };
    match facts {
        RemoteTickFacts::Poll { record, handle } => {
            let ExecutionRequest::RemoteStart(spec) = &record.request else {
                return RemoteTickDecision::Refuse(invalid("remote_controller_request_mismatch"));
            };
            RemoteTickDecision::Observe(match handle {
                Some(handle) => RemoteAction::Reconcile {
                    handle: handle.clone(),
                },
                None => RemoteAction::Prepare {
                    controller_payload_hash: record.payload_hash.clone(),
                    command: spec.command(),
                },
            })
        }
        RemoteTickFacts::Observed { observed, handle } => {
            if let Some(receipt) = &observed.snapshot.record.receipt {
                RemoteTickDecision::Finish(receipt.clone())
            } else if handle.is_none() {
                RemoteTickDecision::Refuse(invalid("remote_handle_missing"))
            } else {
                RemoteTickDecision::ReadCancellation
            }
        }
        RemoteTickFacts::Cancellation {
            observed,
            handle,
            requested,
            can_start,
            start_dispatched,
        } => {
            if requested || (!can_start && !start_dispatched) {
                RemoteTickDecision::Cancel {
                    handle: handle.clone(),
                    persist_request: false,
                    authorization_denied: false,
                }
            } else if !start_dispatched {
                RemoteTickDecision::Authorize
            } else if observed.snapshot.confirmed_live {
                RemoteTickDecision::Renew
            } else {
                unknown(observed)
            }
        }
        RemoteTickFacts::Authorization { handle, admitted } => {
            if admitted {
                RemoteTickDecision::ReadPermitValidity
            } else {
                RemoteTickDecision::Cancel {
                    handle: handle.clone(),
                    persist_request: true,
                    authorization_denied: true,
                }
            }
        }
        RemoteTickFacts::Permit {
            observed,
            handle,
            valid_for_ms,
        } => {
            let valid_for = valid_for_ms.min(MAX_PERMIT_MS);
            if valid_for == 0 {
                return RemoteTickDecision::Refuse(invalid("remote_start_authorization_expired"));
            }
            let permit = StartPermit {
                boot_id: observed.observed_boot_id.clone(),
                observed_boot_ms: observed.observed_boot_ms,
                expires_boot_ms: observed
                    .observed_boot_ms
                    .saturating_add(valid_for)
                    .min(handle.deadline_boot_ms),
            };
            match permit.validate(
                &handle.boot_id,
                observed.observed_boot_ms,
                handle.deadline_boot_ms,
            ) {
                Ok(()) => RemoteTickDecision::Start {
                    handle: handle.clone(),
                    permit,
                },
                Err(error) => RemoteTickDecision::Refuse(error),
            }
        }
        RemoteTickFacts::Renewal { handle, admitted } => {
            if admitted {
                RemoteTickDecision::ReadClock
            } else {
                RemoteTickDecision::Cancel {
                    handle: handle.clone(),
                    persist_request: true,
                    authorization_denied: false,
                }
            }
        }
        RemoteTickFacts::Applied {
            observed,
            authorization_denied,
        } => {
            if let Some(receipt) = &observed.snapshot.record.receipt {
                RemoteTickDecision::Finish(receipt.clone())
            } else if authorization_denied {
                RemoteTickDecision::Refuse(invalid("remote_start_authorization_unavailable"))
            } else if observed.snapshot.confirmed_live {
                RemoteTickDecision::ReadClock
            } else {
                unknown(observed)
            }
        }
        RemoteTickFacts::Clock { observed, now_ms } => {
            if observed.snapshot.confirmed_live {
                RemoteTickDecision::Persist {
                    started_at_unix_ms: observed.snapshot.record.started_at_unix_ms,
                    state: ExecutionState::Running,
                    heartbeat_at_unix_ms: Some(now_ms),
                    detail: "verified remote execution is live; controller and executor identities remain distinct",
                }
            } else {
                unknown(observed)
            }
        }
    }
}

fn tick(
    store: &ExecutionStore,
    record: &mut ExecutionRecord,
    state: &mut ControlState,
    hooks: &mut dyn ExecutionHooks,
    transport: &mut dyn RemoteTransport,
    can_start: bool,
) -> io::Result<bool> {
    let mut observation = None;
    let mut decision = remote_tick_decision(RemoteTickFacts::Poll {
        record,
        handle: state.handle.as_ref(),
    });
    loop {
        decision = match decision {
            RemoteTickDecision::Observe(operation) => {
                observation = Some(observe(transport, store, record, state, operation)?);
                remote_tick_decision(RemoteTickFacts::Observed {
                    observed: observation.as_ref().expect("observation just collected"),
                    handle: state.handle.as_ref(),
                })
            }
            RemoteTickDecision::ReadCancellation => {
                let requested = store.cancellation_requested(&record.execution_ref)?;
                remote_tick_decision(RemoteTickFacts::Cancellation {
                    observed: observation.as_ref().expect("observed before cancellation"),
                    handle: state.handle.as_ref().expect("decision verified handle"),
                    requested,
                    can_start,
                    start_dispatched: state.start_dispatched,
                })
            }
            RemoteTickDecision::Authorize => {
                let admitted = hooks.before_spawn(record).is_ok();
                remote_tick_decision(RemoteTickFacts::Authorization {
                    handle: state.handle.as_ref().expect("decision verified handle"),
                    admitted,
                })
            }
            RemoteTickDecision::ReadPermitValidity => {
                let valid_for_ms = hooks.launch_valid_for_ms(record)?;
                remote_tick_decision(RemoteTickFacts::Permit {
                    observed: observation.as_ref().expect("observed before authorization"),
                    handle: state.handle.as_ref().expect("decision verified handle"),
                    valid_for_ms,
                })
            }
            RemoteTickDecision::Renew => {
                let admitted = hooks.tick(record).is_ok();
                remote_tick_decision(RemoteTickFacts::Renewal {
                    handle: state.handle.as_ref().expect("decision verified handle"),
                    admitted,
                })
            }
            RemoteTickDecision::Cancel {
                handle,
                persist_request,
                authorization_denied,
            } => {
                if persist_request {
                    store.cancel(&record.execution_ref)?;
                }
                observation = Some(observe(
                    transport,
                    store,
                    record,
                    state,
                    RemoteAction::Cancel { handle },
                )?);
                remote_tick_decision(RemoteTickFacts::Applied {
                    observed: observation.as_ref().expect("cancel observation collected"),
                    authorization_denied,
                })
            }
            RemoteTickDecision::Start { handle, permit } => {
                state.start_dispatched = true;
                state.start_permit = Some(permit.clone());
                save_state(store, record, state)?;
                // Persist before the only Start RPC: an uncertain response cannot replay it.
                observation = Some(observe(
                    transport,
                    store,
                    record,
                    state,
                    RemoteAction::Start { handle, permit },
                )?);
                remote_tick_decision(RemoteTickFacts::Applied {
                    observed: observation.as_ref().expect("start observation collected"),
                    authorization_denied: false,
                })
            }
            RemoteTickDecision::ReadClock => {
                // Preserve the record update order even if sampling the clock fails.
                record.started_at_unix_ms = observation
                    .as_ref()
                    .expect("live observation collected")
                    .snapshot
                    .record
                    .started_at_unix_ms;
                record.state = ExecutionState::Running;
                let now_ms = unix_millis()?;
                remote_tick_decision(RemoteTickFacts::Clock {
                    observed: observation.as_ref().expect("live observation collected"),
                    now_ms,
                })
            }
            RemoteTickDecision::Finish(receipt) => {
                store.finish(record, receipt)?;
                super::worker::finalize_hooks(store, record, hooks)?;
                return Ok(true);
            }
            RemoteTickDecision::Persist {
                started_at_unix_ms,
                state: execution_state,
                heartbeat_at_unix_ms,
                detail,
            } => {
                record.started_at_unix_ms = started_at_unix_ms;
                record.state = execution_state;
                record.heartbeat_at_unix_ms = heartbeat_at_unix_ms;
                record.observation_detail = Some(detail.into());
                store.save_record(record)?;
                return Ok(false);
            }
            RemoteTickDecision::Refuse(error) => return Err(error),
        };
    }
}

pub(crate) fn confirmed_live(store: &ExecutionStore, record: &ExecutionRecord) -> io::Result<bool> {
    let state = match load_state(store, record) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    Ok(state.observation.is_some_and(|o| {
        o.response.observation.snapshot.confirmed_live
            && o.round_trip_ms <= MAX_LIVE_PROOF_AGE.as_millis() as u64
            && unix_millis().is_ok_and(|now| {
                now >= o.request_started_at_unix_ms && now - o.request_started_at_unix_ms <= 5_000
            })
    }))
}
pub fn remote_terminal_observed_at(
    record: &ExecutionRecord,
    dir: &Path,
) -> io::Result<Option<u64>> {
    if !matches!(record.request, ExecutionRequest::RemoteStart(_)) {
        return Ok(None);
    }
    let state: ControlState = read_json(&dir.join("remote-control.json"))?;
    if state.controller_node_ref != record.node_ref
        || state.controller_payload_hash != record.payload_hash
        || state.execution_ref != record.execution_ref
    {
        return Err(invalid("remote_controller_identity_mismatch"));
    }
    let observation = state
        .observation
        .ok_or_else(|| invalid("remote_terminal_evidence_missing"))?;
    observation
        .response
        .verify(&observation.request, record, state.handle.as_ref())?;
    if observation.response.observation.snapshot.record.receipt != record.receipt {
        return Err(invalid("remote_terminal_receipt_mismatch"));
    }
    state
        .terminal_observed_at_unix_ms
        .map(Some)
        .ok_or_else(|| invalid("remote_terminal_evidence_missing"))
}
pub fn remote_source_evidence(
    store: &ExecutionStore,
    record: &ExecutionRecord,
) -> io::Result<Option<serde_json::Value>> {
    match load_state(store, record) {
        Ok(state) => Ok(state.observation.map(|o| {
            serde_json::json!({
            "remote_handle":o.response.observation.handle,
            "controller_node":record.node_ref,"executor_node":record.executor_node_ref(),
            "remote_source":o.response.observation.source,
            "received_at_unix_ms":o.received_at_unix_ms})
        })),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    include!("remote_tests.rs");

    struct InspectStart {
        remote: FakeRemote,
        controller: ExecutionStore,
        record: ExecutionRecord,
    }

    impl RemoteTransport for InspectStart {
        fn call(
            &mut self,
            executor: &RemoteExecutorConfig,
            request: &RemoteRequest,
        ) -> io::Result<RemoteResponse> {
            if let RemoteAction::Start { permit, .. } = &request.operation {
                let state = load_state(&self.controller, &self.record)?;
                assert!(state.start_dispatched);
                assert_eq!(state.start_permit.as_ref(), Some(permit));
            }
            self.remote.call(executor, request)
        }
    }

    #[test]
    fn start_is_persisted_before_uncertain_rpc_and_not_replayed() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let store = ExecutionStore::open(root.join("controller"), "controller-node").unwrap();
        let remote = ExecutionStore::open(root.join("executor"), "executor-node").unwrap();
        let artifact = root.join("fixture-artifact");
        fs::write(&artifact, b"not executed by these tests").unwrap();
        fs::set_permissions(&artifact, fs::Permissions::from_mode(0o700)).unwrap();
        let digest = hash_bytes(&fs::read(&artifact).unwrap());
        let mesh = root.join("mesh.json");
        fs::write(&mesh, b"{}").unwrap();
        fs::set_permissions(&mesh, fs::Permissions::from_mode(0o600)).unwrap();
        let metadata = fs::metadata(remote.root()).unwrap();
        let executor = RemoteExecutorConfig {
            executor_ref: "fixture-executor".into(),
            node_ref: remote.node_ref().into(),
            transport: RemoteTransportConfig {
                node_binary: artifact.clone(),
                node_sha256: digest.clone(),
                bridge: artifact.clone(),
                bridge_sha256: digest.clone(),
                fleet_mesh_config: mesh,
                credential_pin: "a".repeat(64),
                target: "shell:fixture-executor".into(),
            },
            worker: artifact,
            worker_sha256: digest,
            endpoint_config: root.join("endpoint.json"),
            endpoint_config_sha256: "c".repeat(64),
            execution_root: remote.root().into(),
            root_device: metadata.dev(),
            root_inode: metadata.ino(),
            max_runtime_ms: 60_000,
            deadline_capability: RemoteDeadlineCapability::LinuxBootWatchdogV1,
        };
        let record = store
            .prepare_remote_start(RemoteStartRequest {
                principal_ref: "principal".into(),
                session_ref: "session".into(),
                request_key: "request".into(),
                argv: vec!["/bin/true".into()],
                cwd: root.into(),
                deadline_unix_ms: unix_millis().unwrap() + 50_000,
                stop_grace_ms: 500,
                executor,
            })
            .unwrap();
        let fixture = Fixture {
            root: root.into(),
            store,
            remote,
            record,
        };
        let mut transport = InspectStart {
            remote: fixture.transport(),
            controller: fixture.store.clone(),
            record: fixture.record.clone(),
        };
        transport.remote.lose_start_ack = true;
        let mut record = fixture.record.clone();
        let mut state = fixture.state();
        let mut hooks = Hooks::default();
        assert!(
            tick(
                &fixture.store,
                &mut record,
                &mut state,
                &mut hooks,
                &mut transport,
                true
            )
            .is_err()
        );
        assert_eq!(transport.remote.starts, 1);
        let mut reloaded = load_state(&fixture.store, &record).unwrap();
        assert!(
            !tick(
                &fixture.store,
                &mut record,
                &mut reloaded,
                &mut hooks,
                &mut transport,
                false
            )
            .unwrap()
        );
        assert_eq!(transport.remote.starts, 1);
        assert_eq!(hooks.renew, 1);
    }
}

#[cfg(test)]
mod decision_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn remote_tick_decision_table() {
        let handle = RemoteHandle {
            version: 1,
            controller_node_ref: "controller".into(),
            executor_node_ref: "executor".into(),
            executor_ref: "worker".into(),
            execution_ref: "execution".into(),
            controller_payload_hash: "controller-hash".into(),
            command_hash: "command-hash".into(),
            worker_sha256: "worker-hash".into(),
            endpoint_config_sha256: "config-hash".into(),
            nonce: "nonce".into(),
            root_device: 1,
            root_inode: 2,
            boot_id: "boot".into(),
            deadline_boot_ms: 10_000,
            deadline_unix_ms: 50_000,
        };
        let request = RemoteStartRequest {
            principal_ref: "principal".into(),
            session_ref: "session".into(),
            request_key: "request".into(),
            argv: vec!["/fixture/command".into()],
            cwd: PathBuf::from("/fixture"),
            deadline_unix_ms: handle.deadline_unix_ms,
            stop_grace_ms: 500,
            executor: RemoteExecutorConfig {
                executor_ref: handle.executor_ref.clone(),
                node_ref: handle.executor_node_ref.clone(),
                transport: RemoteTransportConfig {
                    node_binary: PathBuf::from("/fixture/node"),
                    node_sha256: "node-hash".into(),
                    bridge: PathBuf::from("/fixture/bridge"),
                    bridge_sha256: "bridge-hash".into(),
                    fleet_mesh_config: PathBuf::from("/fixture/mesh"),
                    credential_pin: "pin".into(),
                    target: "fixture".into(),
                },
                worker: PathBuf::from("/fixture/worker"),
                worker_sha256: handle.worker_sha256.clone(),
                endpoint_config: PathBuf::from("/fixture/config"),
                endpoint_config_sha256: handle.endpoint_config_sha256.clone(),
                execution_root: PathBuf::from("/fixture/executions"),
                root_device: handle.root_device,
                root_inode: handle.root_inode,
                max_runtime_ms: 60_000,
                deadline_capability: RemoteDeadlineCapability::LinuxBootWatchdogV1,
            },
        };
        let record = ExecutionRecord {
            schema_version: 1,
            execution_ref: handle.execution_ref.clone(),
            node_ref: handle.controller_node_ref.clone(),
            principal_ref: request.principal_ref.clone(),
            session_ref: request.session_ref.clone(),
            request_key: request.request_key.clone(),
            payload_hash: handle.controller_payload_hash.clone(),
            request: ExecutionRequest::RemoteStart(request.clone()),
            state: ExecutionState::Prepared,
            created_at_unix_ms: 100,
            started_at_unix_ms: Some(200),
            heartbeat_at_unix_ms: None,
            worker: None,
            tree_scope: None,
            process: None,
            observed_members: vec![],
            root_exit: None,
            receipt: None,
            finalization_pending: false,
            finalization_error: None,
            observation_detail: None,
            io_progress: None,
        };
        let pending = RemoteObservation {
            handle: handle.clone(),
            observed_boot_id: handle.boot_id.clone(),
            observed_boot_ms: 1_000,
            snapshot: ExecutionSnapshot {
                record: record.clone(),
                observation: ExecutionObservation::Pending,
                confirmed_live: false,
                worker_lock_held: false,
                scratch: None,
            },
            source: serde_json::Value::Null,
        };
        let mut live = pending.clone();
        live.snapshot.confirmed_live = true;
        live.snapshot.observation = ExecutionObservation::ConfirmedLive;
        let receipt = CompletionReceipt {
            execution_ref: handle.execution_ref.clone(),
            node_ref: handle.executor_node_ref.clone(),
            reason: CompletionReason::Exited,
            started_at_unix_ms: Some(200),
            finished_at_unix_ms: 300,
            exit_code: Some(0),
            signal: None,
            descendant_failure: false,
            tree_complete: true,
            process_may_be_running: false,
            evidence_source: "fixture".into(),
            stdout_path: PathBuf::from("/fixture/stdout"),
            stderr_path: PathBuf::from("/fixture/stderr"),
            detail: None,
            io_result: None,
        };
        let mut terminal = pending.clone();
        terminal.snapshot.record.receipt = Some(receipt.clone());
        let mut invalid_request = record.clone();
        invalid_request.request = ExecutionRequest::Start(request.command());
        let mut different_boot = pending.clone();
        different_boot.observed_boot_id = "other-boot".into();
        let mut deadline_handle = handle.clone();
        deadline_handle.deadline_boot_ms = 2_500;
        let mut expired_handle = handle.clone();
        expired_handle.deadline_boot_ms = pending.observed_boot_ms;

        #[derive(Debug, PartialEq, Eq)]
        enum Expected {
            Prepare,
            Reconcile,
            Finish,
            ReadCancellation,
            Authorize,
            ReadPermitValidity,
            Renew,
            Cancel(bool, bool),
            Start(u64),
            ReadClock,
            Persist(ExecutionState, Option<u64>),
            Refuse(&'static str),
        }
        let cases = [
            (
                "missing handle prepares",
                RemoteTickFacts::Poll {
                    record: &record,
                    handle: None,
                },
                Expected::Prepare,
            ),
            (
                "existing handle reconciles",
                RemoteTickFacts::Poll {
                    record: &record,
                    handle: Some(&handle),
                },
                Expected::Reconcile,
            ),
            (
                "wrong request is refused",
                RemoteTickFacts::Poll {
                    record: &invalid_request,
                    handle: None,
                },
                Expected::Refuse("remote_controller_request_mismatch"),
            ),
            (
                "terminal precedes missing handle",
                RemoteTickFacts::Observed {
                    observed: &terminal,
                    handle: None,
                },
                Expected::Finish,
            ),
            (
                "observation needs handle",
                RemoteTickFacts::Observed {
                    observed: &pending,
                    handle: None,
                },
                Expected::Refuse("remote_handle_missing"),
            ),
            (
                "read cancellation after observation",
                RemoteTickFacts::Observed {
                    observed: &pending,
                    handle: Some(&handle),
                },
                Expected::ReadCancellation,
            ),
            (
                "explicit cancel",
                RemoteTickFacts::Cancellation {
                    observed: &pending,
                    handle: &handle,
                    requested: true,
                    can_start: true,
                    start_dispatched: false,
                },
                Expected::Cancel(false, false),
            ),
            (
                "explicit cancel precedes live renewal",
                RemoteTickFacts::Cancellation {
                    observed: &live,
                    handle: &handle,
                    requested: true,
                    can_start: false,
                    start_dispatched: true,
                },
                Expected::Cancel(false, false),
            ),
            (
                "resumed unstarted cannot start",
                RemoteTickFacts::Cancellation {
                    observed: &pending,
                    handle: &handle,
                    requested: false,
                    can_start: false,
                    start_dispatched: false,
                },
                Expected::Cancel(false, false),
            ),
            (
                "fresh launch asks authorization",
                RemoteTickFacts::Cancellation {
                    observed: &pending,
                    handle: &handle,
                    requested: false,
                    can_start: true,
                    start_dispatched: false,
                },
                Expected::Authorize,
            ),
            (
                "dispatched live only renews",
                RemoteTickFacts::Cancellation {
                    observed: &live,
                    handle: &handle,
                    requested: false,
                    can_start: false,
                    start_dispatched: true,
                },
                Expected::Renew,
            ),
            (
                "uncertain start never replays",
                RemoteTickFacts::Cancellation {
                    observed: &pending,
                    handle: &handle,
                    requested: false,
                    can_start: true,
                    start_dispatched: true,
                },
                Expected::Persist(ExecutionState::Unknown, None),
            ),
            (
                "authorization accepted",
                RemoteTickFacts::Authorization {
                    handle: &handle,
                    admitted: true,
                },
                Expected::ReadPermitValidity,
            ),
            (
                "authorization denied persists cancel",
                RemoteTickFacts::Authorization {
                    handle: &handle,
                    admitted: false,
                },
                Expected::Cancel(true, true),
            ),
            (
                "valid permit starts",
                RemoteTickFacts::Permit {
                    observed: &pending,
                    handle: &handle,
                    valid_for_ms: 2_000,
                },
                Expected::Start(3_000),
            ),
            (
                "permit has maximum duration",
                RemoteTickFacts::Permit {
                    observed: &pending,
                    handle: &handle,
                    valid_for_ms: u64::MAX,
                },
                Expected::Start(5_000),
            ),
            (
                "permit respects remote deadline",
                RemoteTickFacts::Permit {
                    observed: &pending,
                    handle: &deadline_handle,
                    valid_for_ms: 2_000,
                },
                Expected::Start(2_500),
            ),
            (
                "zero authorization expires",
                RemoteTickFacts::Permit {
                    observed: &pending,
                    handle: &handle,
                    valid_for_ms: 0,
                },
                Expected::Refuse("remote_start_authorization_expired"),
            ),
            (
                "changed boot rejects permit",
                RemoteTickFacts::Permit {
                    observed: &different_boot,
                    handle: &handle,
                    valid_for_ms: 2_000,
                },
                Expected::Refuse("remote_start_permit_expired"),
            ),
            (
                "deadline boundary rejects permit",
                RemoteTickFacts::Permit {
                    observed: &pending,
                    handle: &expired_handle,
                    valid_for_ms: 2_000,
                },
                Expected::Refuse("remote_start_permit_expired"),
            ),
            (
                "live tick error persists cancel",
                RemoteTickFacts::Renewal {
                    handle: &handle,
                    admitted: false,
                },
                Expected::Cancel(true, false),
            ),
            (
                "live renewal reads clock",
                RemoteTickFacts::Renewal {
                    handle: &handle,
                    admitted: true,
                },
                Expected::ReadClock,
            ),
            (
                "terminal action completes",
                RemoteTickFacts::Applied {
                    observed: &terminal,
                    authorization_denied: false,
                },
                Expected::Finish,
            ),
            (
                "terminal wins over authorization failure",
                RemoteTickFacts::Applied {
                    observed: &terminal,
                    authorization_denied: true,
                },
                Expected::Finish,
            ),
            (
                "denied unfinished cancel remains error",
                RemoteTickFacts::Applied {
                    observed: &pending,
                    authorization_denied: true,
                },
                Expected::Refuse("remote_start_authorization_unavailable"),
            ),
            (
                "live start reads clock",
                RemoteTickFacts::Applied {
                    observed: &live,
                    authorization_denied: false,
                },
                Expected::ReadClock,
            ),
            (
                "nonlive action stays unknown",
                RemoteTickFacts::Applied {
                    observed: &pending,
                    authorization_denied: false,
                },
                Expected::Persist(ExecutionState::Unknown, None),
            ),
            (
                "heartbeat uses provided clock",
                RemoteTickFacts::Clock {
                    observed: &live,
                    now_ms: 12_345,
                },
                Expected::Persist(ExecutionState::Running, Some(12_345)),
            ),
        ];
        for (name, facts, expected) in cases {
            let actual = match remote_tick_decision(facts) {
                RemoteTickDecision::Observe(RemoteAction::Prepare {
                    controller_payload_hash,
                    command,
                }) => {
                    assert_eq!(controller_payload_hash, record.payload_hash, "{name}");
                    assert_eq!(command, request.command(), "{name}");
                    Expected::Prepare
                }
                RemoteTickDecision::Observe(RemoteAction::Reconcile { handle: actual }) => {
                    assert_eq!(actual, handle, "{name}");
                    Expected::Reconcile
                }
                RemoteTickDecision::Observe(other) => panic!("{name}: unexpected RPC {other:?}"),
                RemoteTickDecision::Finish(actual) => {
                    assert_eq!(actual, receipt, "{name}");
                    Expected::Finish
                }
                RemoteTickDecision::ReadCancellation => Expected::ReadCancellation,
                RemoteTickDecision::Authorize => Expected::Authorize,
                RemoteTickDecision::ReadPermitValidity => Expected::ReadPermitValidity,
                RemoteTickDecision::Renew => Expected::Renew,
                RemoteTickDecision::Cancel {
                    handle: actual,
                    persist_request,
                    authorization_denied,
                } => {
                    assert_eq!(actual, handle, "{name}");
                    Expected::Cancel(persist_request, authorization_denied)
                }
                RemoteTickDecision::Start {
                    handle: actual,
                    permit,
                } => {
                    assert_eq!(actual.execution_ref, handle.execution_ref, "{name}");
                    assert_eq!(permit.boot_id, handle.boot_id, "{name}");
                    assert_eq!(permit.observed_boot_ms, pending.observed_boot_ms, "{name}");
                    assert!(permit.expires_boot_ms <= actual.deadline_boot_ms, "{name}");
                    Expected::Start(permit.expires_boot_ms)
                }
                RemoteTickDecision::ReadClock => Expected::ReadClock,
                RemoteTickDecision::Persist {
                    started_at_unix_ms,
                    state,
                    heartbeat_at_unix_ms,
                    detail,
                } => {
                    assert_eq!(started_at_unix_ms, record.started_at_unix_ms, "{name}");
                    assert_eq!(
                        detail,
                        if state == ExecutionState::Running {
                            "verified remote execution is live; controller and executor identities remain distinct"
                        } else {
                            "remote execution is not proven live; no command replay and no lease renewal"
                        },
                        "{name}"
                    );
                    Expected::Persist(state, heartbeat_at_unix_ms)
                }
                RemoteTickDecision::Refuse(error) => {
                    let Expected::Refuse(expected_error) = expected else {
                        panic!("{name}: unexpected error {error}")
                    };
                    assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{name}");
                    assert_eq!(error.to_string(), expected_error, "{name}");
                    Expected::Refuse(expected_error)
                }
            };
            assert_eq!(actual, expected, "{name}");
        }
    }
}
