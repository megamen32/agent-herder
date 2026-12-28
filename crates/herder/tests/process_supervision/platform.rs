use super::*;

#[cfg(target_os = "linux")]
#[test]
fn systemd_cgroup_proves_empty_after_worker_crash_with_unknown_exit() {
    let bus = PathBuf::from(format!("/run/user/{}/bus", unsafe { libc::geteuid() }));
    if !bus.exists() || !Path::new("/usr/bin/systemd-run").is_file() {
        eprintln!("SKIP systemd cgroup acceptance: no owned user manager on this host");
        return;
    }
    let f = Fixture::new();
    let prepared = f
        .store
        .prepare_start(f.request("cgroup-crash", "printf x >> effect; sleep 20"))
        .unwrap();
    f.store
        .launch_prepared_with_backend(
            &prepared.execution_ref,
            binary(),
            WorkerBackend::SystemdUser,
        )
        .unwrap();
    let live = f.until(&prepared.execution_ref, |s| {
        s.confirmed_live && s.record.tree_scope.is_some()
    });
    let worker = live.record.worker.unwrap();
    unsafe {
        assert_eq!(libc::kill(worker.pid as i32, libc::SIGKILL), 0);
    }
    let ended = f.until(&prepared.execution_ref, |s| s.record.receipt.is_some());
    let receipt = ended.record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::ObservationLost);
    assert_eq!(receipt.exit_code, None);
    assert!(receipt.tree_complete);
    assert!(!receipt.process_may_be_running);
    assert_eq!(receipt.evidence_source, "owned_cgroup_empty");
    assert_eq!(fs::read_to_string(f.root.join("effect")).unwrap(), "x");
}

#[cfg(target_os = "linux")]
#[test]
fn adopted_descendant_failure_is_preserved_after_successful_parent_exit() {
    let f = Fixture::new();
    let r = f.start(f.request(
        "descendant-failure",
        "setsid /bin/sh -c 'sleep 0.15; exit 9' >/dev/null 2>&1 & exit 0",
    ));
    let terminal = f.until(&r.record.execution_ref, |s| s.record.receipt.is_some());
    let receipt = terminal.record.receipt.unwrap();
    assert_eq!(receipt.exit_code, Some(0));
    assert_eq!(receipt.reason, CompletionReason::Exited);
    assert!(receipt.tree_complete);
    assert!(receipt.descendant_failure);
    assert!(!receipt.succeeded());
}

#[test]
fn live_cancellation_stops_owned_setsid_descendants_before_receipt() {
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        os::fd::AsRawFd,
    };

    let root = tempfile::tempdir().unwrap();
    // Fixture cleanup runs while its private home still exists.
    let f = Fixture {
        store: ExecutionStore::open(root.path(), "test-node").unwrap(),
        root: root.path().to_path_buf(),
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut request = f.request("cancel-live", "");
    request.argv = vec![
        "/usr/bin/python3".into(),
        "-c".into(),
        r#"import json, os, signal, socket, sys
signal.signal(signal.SIGTERM, signal.SIG_IGN)
root = os.getpid()
child = os.fork()
if child == 0:
    os.setsid()
    peer = socket.socket(socket.AF_INET)
    peer.connect(("127.0.0.1", int(sys.argv[1])))
    ready = {"root": root, "child": os.getpid(), "sid": os.getsid(0),
             "ignores_term": signal.getsignal(signal.SIGTERM) == signal.SIG_IGN}
    peer.sendall((json.dumps(ready) + "\n").encode())
    peer.recv(1)
    os._exit(0)
os.waitpid(child, 0)
"#
        .into(),
        listener.local_addr().unwrap().port().to_string(),
    ];
    let r = f.start(request);
    let deadline = Instant::now() + Duration::from_secs(8);
    let peer = loop {
        match listener.accept() {
            Ok((peer, _)) => break peer,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("readiness accept failed: {error}"),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "owned descendant did not reach its barrier"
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
    // Darwin accepts inherit nonblocking mode from the readiness listener.
    peer.set_nonblocking(false).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
    let mut line = String::new();
    BufReader::new(&peer).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap();
    let root_pid = u32::try_from(ready["root"].as_u64().unwrap()).unwrap();
    let child_pid = u32::try_from(ready["child"].as_u64().unwrap()).unwrap();
    assert_eq!(ready["sid"].as_u64(), Some(u64::from(child_pid)));
    assert_eq!(ready["ignores_term"], true);
    let live = f.until(&r.record.execution_ref, |s| {
        s.confirmed_live && s.record.process.is_some()
    });
    let root_identity = live.record.process.unwrap();
    assert_eq!(root_identity.pid, root_pid);
    let child_identity = capture_process(child_pid, f.store.node_ref()).unwrap();
    assert_eq!(observe_process(&root_identity), ProcessObservation::Alive);
    assert_eq!(observe_process(&child_identity), ProcessObservation::Alive);
    f.store.cancel(&r.record.execution_ref).unwrap();
    let terminal = f.until(&r.record.execution_ref, |s| s.record.receipt.is_some());
    let receipt = terminal.record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::Cancelled);
    assert!(receipt.tree_complete);
    assert!(!receipt.process_may_be_running);
    for member in [root_identity, child_identity] {
        assert_eq!(observe_process(&member), ProcessObservation::Gone);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn launchd_coalition_survives_worker_loss_until_escaped_child_exits() {
    let f = Fixture::new();
    let mut request = f.request("launchd-worker-crash", "true");
    request.argv = vec!["/usr/bin/python3".into(), "-c".into(),
        "import os,time,pathlib; pathlib.Path('effect').open('a').write('x'); p=os.fork();\nif p==0:\n os.setsid(); pathlib.Path('ready').touch(); end=time.monotonic()+6\n while not pathlib.Path('release').exists() and time.monotonic()<end: time.sleep(.02)\n os._exit(0)\nwhile not pathlib.Path('ready').exists(): time.sleep(.01)\nos._exit(0)".into()];
    let r = f.start(request.clone());
    let reference = r.record.execution_ref;
    let live = f.until(&reference, |s| {
        s.confirmed_live && f.root.join("ready").exists() && s.record.root_exit.is_some()
    });
    let Some(herder::process::ProcessTreeScope::DarwinCoalition(scope)) = live.record.tree_scope
    else {
        panic!("launchd scope missing");
    };
    let killed = Command::new("/bin/launchctl")
        .args([
            "kill",
            "SIGKILL",
            &format!("{}/{}", scope.launchd_domain, scope.launchd_label),
        ])
        .status()
        .unwrap();
    assert!(killed.success());
    let lost = f.until(&reference, |s| {
        !s.worker_lock_held && s.record.state == ExecutionState::Unknown
    });
    assert!(
        lost.record.receipt.is_none(),
        "live escaped child must retain occupancy"
    );
    let prepared = f.store.prepare_start(request).unwrap();
    let repeated = f
        .store
        .launch_prepared_with_backend(&prepared.execution_ref, binary(), backend())
        .unwrap();
    assert!(repeated.record.receipt.is_none());
    assert_eq!(fs::read_to_string(f.root.join("effect")).unwrap(), "x");
    fs::write(f.root.join("release"), b"stop").unwrap();
    let terminal = f.until(&reference, |s| s.record.receipt.is_some());
    let receipt = terminal.record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::ObservationLost);
    assert_eq!(
        receipt.exit_code, None,
        "lost worker result must not be guessed"
    );
    assert!(receipt.tree_complete && !receipt.process_may_be_running);
    assert_eq!(receipt.evidence_source, "owned_launchd_coalition_empty");
}

#[cfg(target_os = "macos")]
#[test]
fn direct_macos_start_fails_before_any_command_effect() {
    let f = Fixture::new();
    let prepared = f
        .store
        .prepare_start(f.request("unsafe-direct", "touch unexpected"))
        .unwrap();
    let error = f
        .store
        .launch_prepared_with_backend(&prepared.execution_ref, binary(), WorkerBackend::Direct)
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert!(!f.root.join("unexpected").exists());
    assert_eq!(
        f.store
            .status(&prepared.execution_ref)
            .unwrap()
            .record
            .state,
        ExecutionState::Prepared
    );
}
