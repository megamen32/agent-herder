use super::*;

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
        "setsid /bin/sh -c 'n=0; while [ ! -e seen-live ] && [ $n -lt 400 ]; do sleep 0.05; n=$((n+1)); done; printf complete > descendant' & exit 0",
    );
    #[cfg(target_os = "macos")]
    let request = {
        let mut r = f.request("descendants", "true");
        r.argv = vec!["/usr/bin/python3".into(), "-c".into(),
            "import os,time,pathlib; p=os.fork();\nif p==0:\n os.setsid(); end=time.monotonic()+20\n while not os.path.exists('seen-live') and time.monotonic()<end: time.sleep(.05)\n pathlib.Path('descendant').write_text('complete'); os._exit(0)\nos._exit(0)".into()];
        r
    };
    let r = f.start(request);
    let reference = r.record.execution_ref;
    // The descendant stays until this test has seen it: a fixed sleep was over
    // before the first look on a slow macOS runner.
    let live = f.until(&reference, |s| s.confirmed_live);
    assert!(live.record.receipt.is_none());
    fs::write(f.root.join("seen-live"), "").unwrap();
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
