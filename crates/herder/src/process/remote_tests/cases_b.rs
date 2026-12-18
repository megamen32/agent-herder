#[test]
fn response_requires_original_node_spec_nonce_root_and_deadline() {
    let f = Fixture::new();
    let mut t = f.transport();
    let req = request(
        &f.record,
        RemoteAction::Prepare {
            controller_payload_hash: f.record.payload_hash.clone(),
            command: match &f.record.request {
                ExecutionRequest::RemoteStart(s) => s.command(),
                _ => panic!(),
            },
        },
    )
    .unwrap();
    let ExecutionRequest::RemoteStart(spec) = &f.record.request else {
        panic!()
    };
    let response = t.call(&spec.executor, &req).unwrap();
    response.verify(&req, &f.record, Some(&t.handle)).unwrap();
    for n in 0..8 {
        let mut altered = response.clone();
        match n {
            0 => altered.request_id = "0".repeat(64),
            1 => altered.observation.handle.nonce = "e".repeat(64),
            2 => altered.observation.handle.root_inode += 1,
            3 => altered.observation.handle.deadline_boot_ms += 1,
            4 => altered.observation.handle.controller_payload_hash = "f".repeat(64),
            5 => altered.observation.snapshot.record.node_ref = "controller-node".into(),
            6 => altered.observation.snapshot.record.principal_ref = "foreign-principal".into(),
            _ => {
                altered.observation.snapshot.record.request =
                    ExecutionRequest::Start(StartRequest {
                        argv: vec!["/bin/false".into()],
                        ..spec.command()
                    })
            }
        }
        assert!(
            altered.verify(&req, &f.record, Some(&t.handle)).is_err(),
            "case {n}"
        );
    }
}

#[test]
fn immutable_permit_does_not_extend_with_retries_latency_or_boot_changes() {
    let p = StartPermit {
        boot_id: "boot-one".into(),
        observed_boot_ms: 1000,
        expires_boot_ms: 3000,
    };
    assert!(p.validate("boot-one", 2999, 5000).is_ok());
    assert!(p.validate("boot-one", 3000, 5000).is_err());
    assert!(p.validate("boot-two", 2000, 5000).is_err());
    assert!(p.validate("boot-one", 999, 5000).is_err());
    assert!(p.validate("boot-one", 2000, 2500).is_err());
    assert!(
        StartPermit {
            expires_boot_ms: 9000,
            ..p
        }
        .validate("boot-one", 2000, 10000)
        .is_err()
    );
}

#[test]
fn unsupported_deadline_or_changed_pin_fails_before_execution_directory() {
    let f = Fixture::new();
    let ExecutionRequest::RemoteStart(mut spec) = f.record.request.clone() else {
        panic!()
    };
    spec.request_key = "unsupported".into();
    spec.executor.deadline_capability = RemoteDeadlineCapability::Unsupported;
    let id = execution_ref_for(&spec.principal_ref, &spec.session_ref, &spec.request_key);
    assert_eq!(
        f.store
            .prepare_remote_start(spec.clone())
            .unwrap_err()
            .kind(),
        io::ErrorKind::Unsupported
    );
    assert!(!f.store.execution_directory(&id).unwrap().exists());
    spec.executor.deadline_capability = RemoteDeadlineCapability::LinuxBootWatchdogV1;
    fs::write(&spec.executor.transport.bridge, b"changed binary").unwrap();
    assert!(f.store.prepare_remote_start(spec).is_err());
    assert!(!f.store.execution_directory(&id).unwrap().exists());
}

#[test]
fn controller_reboot_does_not_prove_remote_completion() {
    let f = Fixture::new();
    let mut record = f.record.clone();
    record.state = ExecutionState::Running;
    record.worker = Some(ProcessIdentity {
        node_ref: record.node_ref.clone(),
        boot_id: "old-controller-boot".into(),
        pid: 1,
        start_ticks: 1,
    });
    f.store.save_record(&record).unwrap();
    let observed = f.store.reconcile(&record.execution_ref).unwrap();
    assert!(observed.record.receipt.is_none());
    assert!(!observed.confirmed_live);
    assert_eq!(observed.observation, ExecutionObservation::Unknown);
}

#[test]
fn delayed_live_response_does_not_renew_or_reset_freshness() {
    let f = Fixture::new();
    let mut t = f.transport();
    let mut record = f.record.clone();
    let mut state = f.state();
    let mut hooks = Hooks::default();
    assert!(!tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, true).unwrap());
    let previous = state.observation.as_ref().unwrap().received_at_unix_ms;
    t.delay_ms = 2_050;
    assert!(tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, false).is_err());
    assert_eq!(hooks.renew, 0);
    assert_eq!(
        state.observation.as_ref().unwrap().received_at_unix_ms,
        previous
    );
    assert_eq!(t.starts, 1);
}

#[test]
fn a_bridge_that_never_reads_stdin_has_a_bounded_timeout() {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "exec /bin/sleep 5"]);
    let started = Instant::now();
    assert!(bounded_bridge_io(command, &vec![b'x'; 65_536], Duration::from_millis(120)).is_err());
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_descendant_retaining_stdout_does_not_block_bridge_completion() {
    let f = Fixture::new();
    let pid_file = f.root.join("pipe-holder.pid");
    let mut command = Command::new("/bin/sh");
    command
        .args([
            "-c",
            "/bin/sleep 2 & printf '%s' \"$!\" > \"$1\"; printf '{}'",
            "fixture",
        ])
        .arg(&pid_file);
    let started = Instant::now();
    assert_eq!(
        bounded_bridge_io(command, b"", Duration::from_millis(500)).unwrap(),
        b"{}"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    // Observe the exact short-lived fixture child until gone. No PID-only kill
    // and no background fixture process is left behind when the test returns.
    let pid = fs::read_to_string(pid_file)
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let identity = capture_process(pid, "fixture-node").unwrap();
    while observe_process(&identity) == ProcessObservation::Alive
        && started.elapsed() < Duration::from_secs(4)
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(observe_process(&identity), ProcessObservation::Gone);
}
