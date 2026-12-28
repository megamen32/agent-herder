use super::*;

#[test]
fn attach_observes_exact_birth_and_never_claims_success_on_disappearance() {
    let f = Fixture::new();
    let mut child = Command::new("/bin/sleep").arg("5").spawn().unwrap();
    let identity = capture_process(child.id(), "test-node").unwrap();
    let mut wrong_birth = identity.clone();
    wrong_birth.start_ticks += 1;
    assert_eq!(observe_process(&wrong_birth), ProcessObservation::Gone);
    let attached = f
        .store
        .prepare_attach(AttachRequest {
            principal_ref: "alice".into(),
            session_ref: "session-on-test-node".into(),
            request_key: "attach".into(),
            process: identity.clone(),
            deadline_unix_ms: Some(unix_millis().unwrap() + 7000),
        })
        .unwrap();
    f.store
        .launch_prepared_with_backend(&attached.execution_ref, binary(), backend())
        .unwrap();
    f.until(&attached.execution_ref, |s| s.confirmed_live);
    assert_eq!(
        f.store.cancel(&attached.execution_ref).unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let done = f.until(&attached.execution_ref, |s| s.record.receipt.is_some());
    let receipt = done.record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::ObservationLost);
    assert_eq!(receipt.exit_code, None);
    assert!(!receipt.tree_complete);
    assert!(
        receipt.process_may_be_running,
        "descendants of an attached process remain unproven"
    );
}
#[cfg(target_os = "linux")]
#[test]
fn lost_direct_supervisor_never_replays_or_guesses_tree_empty() {
    use std::{
        io::{Read, Write},
        os::{fd::AsRawFd, unix::net::UnixListener},
    };

    // Exercise the long private scratch paths accepted by the Cargo gate.
    let scratch_prefix = "long-scratch-".repeat(10);
    let root = tempfile::Builder::new()
        .prefix(&scratch_prefix)
        .tempdir()
        .unwrap();
    // The existing fixture cleans up its own worker before TempDir is dropped.
    let f = Fixture {
        store: ExecutionStore::open(root.path(), "test-node").unwrap(),
        root: root.path().to_path_buf(),
    };
    // Hold our directory fd so binding does not depend on scratch path length.
    let socket_dir = fs::File::open(&f.root).unwrap();
    let socket = format!("/proc/self/fd/{}/ready", socket_dir.as_raw_fd());
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut request = f.request("worker-crash", "");
    request.argv = vec![
        "/usr/bin/python3".into(),
        "-c".into(),
        "import socket, sys\nwith open('effect','a') as f: f.write('x')\ns=socket.socket(socket.AF_UNIX)\ns.connect(sys.argv[1])\ns.sendall(b'R')\ns.recv(1)\n".into(),
        "ready".into(),
    ];
    let r = f.start(request.clone());
    let reference = r.record.execution_ref;
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut peer = loop {
        match listener.accept() {
            Ok((peer, _)) => break peer,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("readiness accept failed: {error}"),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "owned command did not reach its barrier"
        );
        let mut fd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let result = unsafe {
            libc::poll(
                &mut fd,
                1,
                remaining.as_millis().clamp(1, i32::MAX as u128) as i32,
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted, "{error}");
        }
    };
    peer.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
    let mut ready = [0];
    peer.read_exact(&mut ready).unwrap();
    assert_eq!(ready, *b"R");
    let live = f.until(&reference, |s| {
        s.confirmed_live && s.record.process.is_some()
    });
    let process = live.record.process.unwrap();
    let worker = live.record.worker.unwrap();
    assert_eq!(observe_process(&worker), ProcessObservation::Alive);
    unsafe {
        assert_eq!(libc::kill(worker.pid as i32, libc::SIGKILL), 0);
    }
    let gone = f.until(&reference, |s| {
        s.observation == ExecutionObservation::Unknown && !s.worker_lock_held
    });
    assert_eq!(gone.record.state, ExecutionState::Unknown);
    assert!(gone.record.receipt.is_none());
    assert_eq!(observe_process(&process), ProcessObservation::Alive);
    let repeated = f.store.prepare_start(request).unwrap();
    let snapshot = f
        .store
        .launch_prepared_with_backend(&repeated.execution_ref, binary(), backend())
        .unwrap();
    assert_eq!(snapshot.record.state, ExecutionState::Unknown);
    assert_eq!(fs::read_to_string(f.root.join("effect")).unwrap(), "x");
    peer.write_all(b"R").unwrap();
}

#[test]
fn receipt_written_before_record_is_recovered_without_reexecution() {
    let f = Fixture::new();
    let r = f.start(f.request("receipt-boundary", "printf x >> effect"));
    let finished = f.until(&r.record.execution_ref, |s| {
        s.record.receipt.is_some() && !s.record.finalization_pending
    });
    // Simulate an older record surviving while the atomically written receipt survived.
    let mut raw = finished.record;
    raw.receipt = None;
    raw.state = ExecutionState::Running;
    raw.finalization_pending = false;
    let path = f
        .store
        .execution_directory(&raw.execution_ref)
        .unwrap()
        .join("record.json");
    fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
    let read = ExecutionStore::from_existing_root(&f.root)
        .unwrap()
        .status(&raw.execution_ref)
        .unwrap();
    let receipt = read.record.receipt.unwrap();
    assert!(receipt.succeeded());
    assert!(read.record.finalization_pending);
    let mut wrong_receipt = receipt.clone();
    wrong_receipt.finished_at_unix_ms += 1;
    assert!(
        f.store
            .acknowledge_finalization(&raw.execution_ref, &wrong_receipt)
            .is_err()
    );
    assert!(
        f.store
            .status(&raw.execution_ref)
            .unwrap()
            .record
            .finalization_pending
    );
    f.store
        .acknowledge_finalization(&raw.execution_ref, &receipt)
        .unwrap();
    assert!(
        !f.store
            .status(&raw.execution_ref)
            .unwrap()
            .record
            .finalization_pending
    );
    assert_eq!(fs::read_to_string(f.root.join("effect")).unwrap(), "x");
}
