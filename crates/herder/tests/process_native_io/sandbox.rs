use super::*;

#[test]
fn native_io_sandbox_probe_requires_positive_exec_acknowledgement() {
    let f = Fixture::new();
    let request = f.isolated_request("sandbox-probe", vec!["/usr/bin/true"]);
    let isolation = request.io.unwrap().isolation.unwrap();
    // A configured launcher that simply exits zero cannot prove that the
    // required namespaces and inner exec succeeded, regardless of its version.
    fs::copy("/usr/bin/true", &isolation.bubblewrap).unwrap();
    assert!(herder::process::isolation::available(&isolation).is_err());
}

#[test]
fn native_io_sandbox_lost_helper_after_effect_requires_reconciliation_without_replay() {
    let f = Fixture::new();
    let request = f.isolated_request(
        "sandbox-lost-helper",
        vec!["/bin/sh", "-c", "printf x >> marker; sleep 20"],
    );
    let workspace = request.cwd.clone();
    let execution = f.start(request.clone());
    let deadline = Instant::now() + Duration::from_secs(3);
    while !workspace.join("marker").exists() {
        assert!(Instant::now() < deadline, "isolated target never started");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(f.kill_isolated_helper(&execution));
    let receipt = f.complete(&execution).record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::ObservationLost);
    assert_eq!(receipt.exit_code, None);
    assert_eq!(receipt.signal, None);
    assert!(receipt.tree_complete);
    assert_eq!(fs::read(workspace.join("marker")).unwrap(), b"x");
    let reopened = ExecutionStore::from_existing_root(f.store.root()).unwrap();
    assert_eq!(
        reopened.prepare_start(request).unwrap().execution_ref,
        execution
    );
    reopened
        .launch_prepared_with_backend(
            &execution,
            Path::new(env!("CARGO_BIN_EXE_herder_process_worker")),
            WorkerBackend::Direct,
        )
        .unwrap();
    assert_eq!(fs::read(workspace.join("marker")).unwrap(), b"x");
}

#[test]
fn native_io_sandbox_helper_is_private_namespace_init_without_a_stealable_status_fd() {
    let f = Fixture::new();
    let request = f.isolated_request(
        "sandbox-helper-isolation",
        vec![
            "/bin/sh", "-c",
            "test \"$PPID\" = 1 || exit 78; for fd in /proc/1/fd/*; do readlink \"$fd\" 2>/dev/null && exit 79; done; for fd in /proc/self/fd/[3-9]*; do target=$(readlink \"$fd\") || continue; case \"$target\" in socket:*) exit 80;; esac; done; printf isolated",
        ],
    );
    let execution = f.start(request);
    let receipt = f.complete(&execution).record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::Exited);
    assert_eq!(receipt.exit_code, Some(0));
    assert_eq!(f.logs(&execution).0, b"isolated");
}

#[test]
fn native_io_sandbox_cancellation_and_timeout_keep_the_stop_reason_without_a_helper_receipt() {
    let f = Fixture::new();
    for (key, cancel, expected) in [
        ("sandbox-timeout", false, CompletionReason::TimedOut),
        ("sandbox-cancel", true, CompletionReason::Cancelled),
    ] {
        let mut request = f.isolated_request(
            key,
            vec![
                "/bin/sh",
                "-c",
                "trap '' TERM; printf started > marker; setsid /bin/sleep 20 & /bin/sleep 20",
            ],
        );
        // Keep the command alive through graceful stop. Inject helper loss
        // after the worker records the reason, before its forced-stop grace.
        request.stop_grace_ms = 5000;
        let marker = request.cwd.join("marker");
        if !cancel {
            request.deadline_unix_ms = Some(unix_millis().unwrap() + 1000);
        }
        let execution = f.start(request);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !marker.exists() {
            assert!(Instant::now() < deadline, "isolated target never started");
            thread::sleep(Duration::from_millis(10));
        }
        if cancel {
            f.store.cancel(&execution).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while !f
            .store
            .status(&execution)
            .unwrap()
            .record
            .observation_detail
            .is_some_and(|detail| detail.starts_with(&format!("{expected:?}:")))
        {
            assert!(
                Instant::now() < deadline,
                "worker did not record the stop reason"
            );
            thread::sleep(Duration::from_millis(10));
        }
        f.kill_isolated_helper(&execution);
        let receipt = f.complete(&execution).record.receipt.unwrap();
        assert_eq!(receipt.reason, expected);
        assert!(receipt.tree_complete);
        assert!(!receipt.process_may_be_running);
        // The helper was part of the stopped tree. Its missing receipt must
        // not turn a verified cancellation into uncertainty or wrapper exit.
        assert_eq!(receipt.exit_code, None);
    }
}

#[test]
fn native_io_rejects_mismatched_execution_identity_before_command_effect() {
    let f = Fixture::new();
    let mut value = serde_json::to_value(f.request(
        "identity",
        vec!["/bin/sh", "-c", "touch marker"],
        "",
        65536,
    ))
    .unwrap();
    value["io"]["expected_uid"] = json!(unsafe { libc::geteuid() } + 1);
    let request: StartRequest = serde_json::from_value(value).unwrap();
    match f.store.prepare_start(request) {
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied),
        Ok(record) => {
            f.store
                .launch_prepared_with_backend(
                    &record.execution_ref,
                    Path::new(env!("CARGO_BIN_EXE_herder_process_worker")),
                    WorkerBackend::Direct,
                )
                .unwrap();
            assert_eq!(
                f.complete(&record.execution_ref)
                    .record
                    .receipt
                    .unwrap()
                    .reason,
                CompletionReason::LaunchFailed
            );
        }
    }
    assert!(!f.directory.path().join("marker").exists());
}
