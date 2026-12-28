include!("../remote_tests/fixture.rs");
include!("../remote_tests/cases_a.rs");
include!("../remote_tests/cases_b.rs");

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
