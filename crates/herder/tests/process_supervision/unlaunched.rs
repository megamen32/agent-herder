use super::*;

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
