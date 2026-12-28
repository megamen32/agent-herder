use super::*;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
};

struct Fixture {
    root: PathBuf,
    store: ExecutionStore,
    remote: ExecutionStore,
    record: ExecutionRecord,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "herder-remote-fixture-{}-{}",
            std::process::id(),
            random_id().unwrap()
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let store = ExecutionStore::open(root.join("controller"), "controller-node").unwrap();
        let remote = ExecutionStore::open(root.join("executor"), "executor-node").unwrap();
        let artifact = root.join("fixture-artifact");
        fs::write(&artifact, b"not executed by these tests").unwrap();
        fs::set_permissions(&artifact, fs::Permissions::from_mode(0o700)).unwrap();
        let digest = hash_bytes(&fs::read(&artifact).unwrap());
        let mesh = root.join("mesh.json");
        fs::write(&mesh, b"{}").unwrap();
        fs::set_permissions(&mesh, fs::Permissions::from_mode(0o600)).unwrap();
        let m = fs::metadata(remote.root()).unwrap();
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
            worker: artifact.clone(),
            worker_sha256: digest,
            endpoint_config: root.join("endpoint.json"),
            endpoint_config_sha256: "c".repeat(64),
            execution_root: remote.root().into(),
            root_device: m.dev(),
            root_inode: m.ino(),
            max_runtime_ms: 60_000,
            deadline_capability: RemoteDeadlineCapability::LinuxBootWatchdogV1,
        };
        let record = store
            .prepare_remote_start(RemoteStartRequest {
                principal_ref: "principal".into(),
                session_ref: "session".into(),
                request_key: "request".into(),
                argv: vec!["/bin/true".into()],
                cwd: root.clone(),
                deadline_unix_ms: unix_millis().unwrap() + 50_000,
                stop_grace_ms: 500,
                executor,
            })
            .unwrap();
        Self {
            root,
            store,
            remote,
            record,
        }
    }
    fn state(&self) -> ControlState {
        ControlState {
            version: 1,
            controller_node_ref: self.record.node_ref.clone(),
            execution_ref: self.record.execution_ref.clone(),
            controller_payload_hash: self.record.payload_hash.clone(),
            handle: None,
            start_dispatched: false,
            start_permit: None,
            observation: None,
            terminal_observed_at_unix_ms: None,
        }
    }
    fn transport(&self) -> FakeRemote {
        let ExecutionRequest::RemoteStart(spec) = &self.record.request else {
            panic!()
        };
        let record = self.remote.prepare_start(spec.command()).unwrap();
        let boot = capture_process(std::process::id(), self.remote.node_ref())
            .unwrap()
            .boot_id;
        FakeRemote {
            store: self.remote.clone(),
            record: record.clone(),
            handle: RemoteHandle {
                version: 1,
                controller_node_ref: self.record.node_ref.clone(),
                executor_node_ref: record.node_ref.clone(),
                executor_ref: spec.executor.executor_ref.clone(),
                execution_ref: record.execution_ref.clone(),
                controller_payload_hash: self.record.payload_hash.clone(),
                command_hash: record.payload_hash.clone(),
                worker_sha256: spec.executor.worker_sha256.clone(),
                endpoint_config_sha256: spec.executor.endpoint_config_sha256.clone(),
                nonce: "b".repeat(64),
                root_device: spec.executor.root_device,
                root_inode: spec.executor.root_inode,
                boot_id: boot,
                deadline_boot_ms: 100_000,
                deadline_unix_ms: spec.deadline_unix_ms,
            },
            calls: vec![],
            starts: 0,
            lose_start_ack: false,
            lose_prepare_ack: false,
            unavailable: false,
            changed_node: false,
            terminal: false,
            delay_ms: 0,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct FakeRemote {
    store: ExecutionStore,
    record: ExecutionRecord,
    handle: RemoteHandle,
    calls: Vec<String>,
    starts: usize,
    lose_start_ack: bool,
    lose_prepare_ack: bool,
    unavailable: bool,
    changed_node: bool,
    terminal: bool,
    delay_ms: u64,
}
impl RemoteTransport for FakeRemote {
    fn call(
        &mut self,
        _: &RemoteExecutorConfig,
        request: &RemoteRequest,
    ) -> io::Result<RemoteResponse> {
        let action = match request.operation {
            RemoteAction::Prepare { .. } => "prepare",
            RemoteAction::Start { .. } => "start",
            RemoteAction::Status { .. } => "status",
            RemoteAction::Reconcile { .. } => "reconcile",
            RemoteAction::Cancel { .. } => "cancel",
        };
        self.calls.push(action.into());
        std::thread::sleep(Duration::from_millis(self.delay_ms));
        if self.unavailable {
            return Err(invalid("fixture_network_lost"));
        }
        if action == "prepare" && self.lose_prepare_ack {
            self.lose_prepare_ack = false;
            return Err(invalid("fixture_prepare_ack_lost"));
        }
        if let RemoteAction::Start { handle, permit } = &request.operation {
            assert_eq!(*handle, self.handle);
            permit.validate(&self.handle.boot_id, 1_000, self.handle.deadline_boot_ms)?;
            self.starts += 1;
            self.record.state = ExecutionState::Running;
            self.record.started_at_unix_ms = Some(unix_millis()?);
            let identity = capture_process(std::process::id(), self.store.node_ref())?;
            self.record.worker = Some(identity.clone());
            self.record.process = Some(identity);
            self.record.heartbeat_at_unix_ms = Some(unix_millis()?);
            if self.lose_start_ack {
                self.lose_start_ack = false;
                return Err(invalid("fixture_start_ack_lost"));
            }
        }
        if matches!(request.operation, RemoteAction::Cancel { .. }) {
            self.terminal = true
        }
        if self.terminal && self.record.receipt.is_none() {
            let receipt = CompletionReceipt {
                io_result: None,
                execution_ref: self.record.execution_ref.clone(),
                node_ref: self.store.node_ref().into(),
                reason: if action == "cancel" {
                    CompletionReason::Cancelled
                } else {
                    CompletionReason::Exited
                },
                started_at_unix_ms: self.record.started_at_unix_ms,
                finished_at_unix_ms: unix_millis()?,
                exit_code: Some(0),
                signal: None,
                descendant_failure: false,
                tree_complete: true,
                process_may_be_running: false,
                evidence_source: "fixture_exact_executor_receipt".into(),
                stdout_path: self.store.root().join("stdout.log"),
                stderr_path: self.store.root().join("stderr.log"),
                detail: None,
            };
            self.record.receipt = Some(receipt);
            self.record.state = ExecutionState::Finished;
        }
        let live = self.record.state == ExecutionState::Running;
        let observation = RemoteObservation {
            handle: self.handle.clone(),
            observed_boot_id: self.handle.boot_id.clone(),
            observed_boot_ms: 1_000,
            source: serde_json::json!({"execution_ref":self.record.execution_ref,"executor_node":self.record.node_ref,
                "request_digest":self.record.payload_hash,"source":null}),
            snapshot: ExecutionSnapshot {
                scratch: None,
                record: self.record.clone(),
                observation: if live {
                    ExecutionObservation::ConfirmedLive
                } else if self.terminal {
                    ExecutionObservation::Terminal
                } else {
                    ExecutionObservation::Pending
                },
                confirmed_live: live,
                worker_lock_held: live,
            },
        };
        Ok(RemoteResponse {
            version: 1,
            request_id: request.request_id.clone(),
            controller_node_ref: request.controller_node_ref.clone(),
            executor_node_ref: if self.changed_node {
                "impostor".into()
            } else {
                request.executor_node_ref.clone()
            },
            executor_ref: request.executor_ref.clone(),
            observation,
        })
    }
}
#[derive(Default)]
struct Hooks {
    before: usize,
    renew: usize,
    terminal: usize,
    deny: bool,
}
impl ExecutionHooks for Hooks {
    fn before_spawn(&mut self, _: &ExecutionRecord) -> io::Result<()> {
        self.before += 1;
        if self.deny {
            Err(invalid("expired claim"))
        } else {
            Ok(())
        }
    }
    fn tick(&mut self, _: &ExecutionRecord) -> io::Result<()> {
        self.renew += 1;
        if self.deny {
            Err(invalid("expired claim"))
        } else {
            Ok(())
        }
    }
    fn terminal(&mut self, _: &ExecutionRecord, _: &CompletionReceipt) -> io::Result<()> {
        self.terminal += 1;
        Ok(())
    }
    fn launch_valid_for_ms(&mut self, _: &ExecutionRecord) -> io::Result<u64> {
        Ok(2_000)
    }
}

