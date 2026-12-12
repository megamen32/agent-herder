#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::process::UnlaunchedCancellation;
use herder::process::{
    AttachRequest, CompletionReason, ExecutionSnapshot, ExecutionState, ExecutionStore,
    ProcessObservation, StartRequest, WorkerBackend, capture_process, execution_ref_for,
    observe_process, unix_millis,
};
#[cfg(target_os = "linux")]
use herder::process::{ExecutionObservation, ExecutionRequest};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
#[cfg(target_os = "linux")]
fn backend() -> WorkerBackend {
    WorkerBackend::Direct
}
#[cfg(target_os = "macos")]
fn backend() -> WorkerBackend {
    WorkerBackend::LaunchdUser
}

fn binary() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_herder_process_worker"))
}

struct Fixture {
    root: PathBuf,
    store: ExecutionStore,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "herder-process-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = ExecutionStore::open(&root, "test-node").unwrap();
        Self { root, store }
    }
    fn request(&self, key: &str, script: &str) -> StartRequest {
        StartRequest {
            scratch: None,
            io: None,
            principal_ref: "alice".into(),
            session_ref: "session-on-test-node".into(),
            request_key: key.into(),
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            cwd: self.root.clone(),
            deadline_unix_ms: None,
            stop_grace_ms: 200,
        }
    }
    fn start(&self, request: StartRequest) -> ExecutionSnapshot {
        let r = self.store.prepare_start(request).unwrap();
        self.store
            .launch_prepared_with_backend(&r.execution_ref, binary(), backend())
            .unwrap()
    }
    fn until(
        &self,
        reference: &str,
        predicate: impl Fn(&ExecutionSnapshot) -> bool,
    ) -> ExecutionSnapshot {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let s = self.store.reconcile(reference).unwrap();
            if predicate(&s) {
                return s;
            }
            if Instant::now() >= deadline {
                let logs = fs::read_to_string(
                    self.store
                        .execution_directory(reference)
                        .unwrap()
                        .join("supervisor.log"),
                )
                .unwrap_or_default();
                panic!("execution did not reach expected state: {s:?}\n{logs}");
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(entries) = fs::read_dir(&self.root) {
            let refs: Vec<String> = entries
                .filter_map(Result::ok)
                .filter_map(|v| v.file_name().into_string().ok())
                .filter(|v| v.starts_with("exec-"))
                .collect();
            for r in &refs {
                let _ = self.store.cancel(r);
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let alive = refs
                    .iter()
                    .filter_map(|r| self.store.status(r).ok())
                    .any(|s| {
                        s.record
                            .worker
                            .as_ref()
                            .is_some_and(|p| observe_process(p) == ProcessObservation::Alive)
                    });
                if !alive || Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            #[cfg(target_os = "linux")]
            for r in refs {
                if let Ok(s) = self.store.status(&r) {
                    if matches!(s.record.request, ExecutionRequest::Start(_))
                        && let Some(p) = &s.record.process
                        && observe_process(p) == ProcessObservation::Alive
                        && unsafe { libc::getpgid(p.pid as i32) } == p.pid as i32
                    {
                        unsafe {
                            libc::kill(-(p.pid as i32), libc::SIGKILL);
                        }
                    }
                    if let Some(p) = &s.record.worker
                        && observe_process(p) == ProcessObservation::Alive
                    {
                        unsafe {
                            libc::kill(p.pid as i32, libc::SIGKILL);
                        }
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        if let Ok(entries) = fs::read_dir(&self.root) {
            for entry in entries.filter_map(Result::ok) {
                if let Ok(bytes) = fs::read(entry.path().join("launchd.json")) {
                    if let Ok(intent) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        if let (Some(domain), Some(label)) =
                            (intent["domain"].as_str(), intent["label"].as_str())
                        {
                            let _ = Command::new("/bin/launchctl")
                                .args(["bootout", &format!("{domain}/{label}")])
                                .stdout(std::process::Stdio::null())
                                .stderr(std::process::Stdio::null())
                                .status();
                        }
                    }
                }
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn scoped_request_identity_and_changed_payload_conflict() {
    let f = Fixture::new();
    let request = f.request("same-key", "true");
    let first = f.store.prepare_start(request.clone()).unwrap();
    let repeated = f.store.prepare_start(request.clone()).unwrap();
    assert_eq!(first.execution_ref, repeated.execution_ref);
    assert_eq!(first.payload_hash, repeated.payload_hash);
    assert_ne!(
        execution_ref_for("alice", "session-a", "same-key"),
        execution_ref_for("alice", "session-b", "same-key")
    );
    let mut changed = request;
    changed.argv = vec!["/bin/false".into()];
    assert_eq!(
        f.store.prepare_start(changed).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert!(f.store.execution_directory("../escape").is_err());
    let restarted = ExecutionStore::from_existing_root(&f.root).unwrap();
    assert_eq!(
        restarted.status(&first.execution_ref).unwrap().record.state,
        ExecutionState::Prepared
    );
}
#[test]
fn immediate_registration_restart_and_concurrent_retries_run_one_command() {
    let f = Fixture::new();
    let mut request = f.request(
        "one-effect",
        "printf x >> effect; while test ! -f release; do sleep 0.02; done; printf done; exit 7",
    );
    request.deadline_unix_ms = Some(unix_millis().unwrap() + 10_000);
    // A causal barrier proves registration returned independently of completion;
    // filesystem scheduling latency must not turn this into a benchmark.
    let r = f.start(request.clone());
    assert!(
        r.record.receipt.is_none(),
        "registration waited for the command"
    );
    let reference = r.record.execution_ref;
    let store = Arc::new(ExecutionStore::from_existing_root(&f.root).unwrap());
    let threads: Vec<_> = (0..6)
        .map(|_| {
            let store = store.clone();
            let request = request.clone();
            thread::spawn(move || {
                let prepared = store.prepare_start(request).unwrap();
                store
                    .launch_prepared_with_backend(&prepared.execution_ref, binary(), backend())
                    .unwrap();
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert!(store.status(&reference).unwrap().record.receipt.is_none());
    fs::write(f.root.join("release"), b"complete").unwrap();
    let finished = f.until(&reference, |s| s.record.receipt.is_some());
    let receipt = finished.record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::Exited);
    assert_eq!(receipt.exit_code, Some(7));
    assert_eq!(receipt.signal, None);
    assert!(receipt.tree_complete);
    assert!(!receipt.succeeded());
    assert_eq!(fs::read_to_string(f.root.join("effect")).unwrap(), "x");
    assert_eq!(fs::read_to_string(receipt.stdout_path).unwrap(), "done");
}
#[test]
fn parent_exit_waits_for_background_and_setsid_descendants() {
    let f = Fixture::new();
    #[cfg(target_os = "linux")]
    let request = f.request(
        "descendants",
        "setsid /bin/sh -c 'sleep 0.5; printf complete > descendant' & exit 0",
    );
    #[cfg(target_os = "macos")]
    let request = {
        let mut r = f.request("descendants", "true");
        r.argv = vec!["/usr/bin/python3".into(), "-c".into(),
            "import os,time,pathlib; p=os.fork();\nif p==0:\n os.setsid(); time.sleep(.5); pathlib.Path('descendant').write_text('complete'); os._exit(0)\nos._exit(0)".into()];
        r
    };
    let r = f.start(request);
    let reference = r.record.execution_ref;
    let live = f.until(&reference, |s| s.confirmed_live);
    assert!(live.record.receipt.is_none());
    let finished = f.until(&reference, |s| s.record.receipt.is_some());
    assert_eq!(
        fs::read_to_string(f.root.join("descendant")).unwrap(),
        "complete"
    );
    assert!(finished.record.receipt.unwrap().succeeded());
}
#[test]
fn absolute_deadline_survives_reopen_and_stops_owned_tree() {
    let f = Fixture::new();
    let mut request = f.request("deadline", "trap '' TERM; sleep 10");
    let deadline = unix_millis().unwrap() + 350;
    request.deadline_unix_ms = Some(deadline);
    let r = f.start(request);
    let reference = r.record.execution_ref;
    let restarted = ExecutionStore::from_existing_root(&f.root).unwrap();
    assert_eq!(
        restarted
            .status(&reference)
            .unwrap()
            .record
            .request
            .deadline(),
        Some(deadline)
    );
    let finished = f.until(&reference, |s| s.record.receipt.is_some());
    let receipt = finished.record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::TimedOut);
    assert!(receipt.tree_complete);
    assert!(!receipt.process_may_be_running);
    assert!(receipt.finished_at_unix_ms < deadline + 3000);
}
#[test]
fn cancellation_before_launch_has_no_command_effect() {
    let f = Fixture::new();
    let prepared = f
        .store
        .prepare_start(f.request("cancel", "printf unexpected > effect"))
        .unwrap();
    f.store.cancel(&prepared.execution_ref).unwrap();
    f.store
        .launch_prepared_with_backend(&prepared.execution_ref, binary(), backend())
        .unwrap();
    let r = f.until(&prepared.execution_ref, |s| s.record.receipt.is_some());
    let receipt = r.record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::Cancelled);
    assert!(receipt.tree_complete);
    assert_eq!(receipt.exit_code, None);
    assert!(!f.root.join("effect").exists());
}
#[test]
fn failed_exec_is_a_known_failure_without_invented_exit_code() {
    let f = Fixture::new();
    let mut request = f.request("bad-executable", "true");
    request.argv = vec!["/nonexistent/herder-fixture-command".into()];
    let r = f.start(request);
    let r = f.until(&r.record.execution_ref, |s| s.record.receipt.is_some());
    let receipt = r.record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::LaunchFailed);
    assert_eq!(receipt.exit_code, None);
    assert!(receipt.tree_complete);
    assert!(!receipt.succeeded());
}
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

#[test]
fn unlaunched_cancellation_is_durable_and_late_launch_cannot_run_the_command() {
    let f = Fixture::new();
    let prepared = f
        .store
        .prepare_start(f.request("never-launched", "printf unexpected > effect"))
        .unwrap();
    let UnlaunchedCancellation::Cancelled(cancelled) = f
        .store
        .try_cancel_unlaunched(&prepared.execution_ref)
        .unwrap()
    else {
        panic!("unused execution admission was not cancelled");
    };
    let receipt = cancelled.record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::Cancelled);
    assert_eq!(receipt.started_at_unix_ms, None);
    assert_eq!(receipt.exit_code, None);
    assert!(receipt.tree_complete && !receipt.process_may_be_running);
    assert_eq!(
        receipt.evidence_source,
        "herder_prepared_execution_fenced_before_launch"
    );
    assert!(!cancelled.worker_lock_held);
    // Even an already queued caller may only finalize the saved receipt.
    f.store
        .launch_prepared_with_backend(&prepared.execution_ref, binary(), backend())
        .unwrap();
    f.until(&prepared.execution_ref, |s| {
        s.record.receipt.is_some() && !s.record.finalization_pending
    });
    assert!(!f.root.join("effect").exists());
    let reopened = ExecutionStore::from_existing_root(&f.root).unwrap();
    let UnlaunchedCancellation::AlreadyTerminal(repeated) = reopened
        .try_cancel_unlaunched(&prepared.execution_ref)
        .unwrap()
    else {
        panic!("terminal cancellation was not preserved");
    };
    assert_eq!(repeated.record.receipt.as_ref(), Some(&receipt));
}

#[test]
fn unlaunched_cancellation_refuses_launch_markers_and_uncertain_states() {
    let f = Fixture::new();
    let prepared = f
        .store
        .prepare_start(f.request("uncertain-admission", "true"))
        .unwrap();
    let dir = f
        .store
        .execution_directory(&prepared.execution_ref)
        .unwrap();
    for name in ["launch.json", "launchd.json", "launchd.plist"] {
        fs::write(dir.join(name), b"existing launch admission").unwrap();
        assert!(matches!(
            f.store
                .try_cancel_unlaunched(&prepared.execution_ref)
                .unwrap(),
            UnlaunchedCancellation::NotProven(_)
        ));
        assert!(!dir.join("receipt.json").exists());
        assert!(!dir.join("cancel.json").exists());
        fs::remove_file(dir.join(name)).unwrap();
    }
    let mut uncertain = prepared.clone();
    uncertain.state = ExecutionState::Starting;
    fs::write(
        dir.join("record.json"),
        serde_json::to_vec(&uncertain).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        f.store
            .try_cancel_unlaunched(&prepared.execution_ref)
            .unwrap(),
        UnlaunchedCancellation::NotProven(_)
    ));
    assert!(!dir.join("receipt.json").exists());
}

#[test]
fn unlaunched_cancellation_never_claims_an_attached_process_has_no_effect() {
    let f = Fixture::new();
    let mut child = Command::new("/bin/sleep").arg("5").spawn().unwrap();
    let identity = capture_process(child.id(), "test-node").unwrap();
    let record = f
        .store
        .prepare_attach(AttachRequest {
            principal_ref: "alice".into(),
            session_ref: "session-on-test-node".into(),
            request_key: "external-no-effect-refusal".into(),
            process: identity.clone(),
            deadline_unix_ms: None,
        })
        .unwrap();
    assert!(matches!(
        f.store
            .try_cancel_unlaunched(&record.execution_ref)
            .unwrap(),
        UnlaunchedCancellation::NotProven(_)
    ));
    assert!(
        f.store
            .status(&record.execution_ref)
            .unwrap()
            .record
            .receipt
            .is_none()
    );
    assert_eq!(observe_process(&identity), ProcessObservation::Alive);
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn unlaunched_cancellation_does_not_stop_an_admitted_command() {
    let f = Fixture::new();
    let mut request = f.request(
        "already-admitted",
        "printf ready > ready; while test ! -f release; do sleep 0.02; done",
    );
    request.deadline_unix_ms = Some(unix_millis().unwrap() + 7000);
    let execution = f.start(request);
    f.until(&execution.record.execution_ref, |s| {
        s.confirmed_live && f.root.join("ready").exists()
    });
    assert!(matches!(
        f.store
            .try_cancel_unlaunched(&execution.record.execution_ref)
            .unwrap(),
        UnlaunchedCancellation::NotProven(_)
    ));
    let dir = f
        .store
        .execution_directory(&execution.record.execution_ref)
        .unwrap();
    assert!(!dir.join("cancel.json").exists());
    assert!(!dir.join("receipt.json").exists());
    fs::write(f.root.join("release"), b"complete").unwrap();
    let terminal = f.until(&execution.record.execution_ref, |s| {
        s.record.receipt.is_some()
    });
    assert!(terminal.record.receipt.unwrap().succeeded());
}
