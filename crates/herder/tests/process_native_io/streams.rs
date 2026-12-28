use super::*;

#[test]
fn native_io_uses_private_creation_mask_without_changing_legacy_commands() {
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};

    let f = Fixture::new();
    for (native, name, expected_mode) in [
        (true, "native-created", 0o600),
        (false, "legacy-created", 0o664),
    ] {
        let script = format!(": > {name}");
        let mut request = f.request(name, vec!["/bin/sh", "-c", &script], "", 65536);
        if !native {
            request.io = None;
        }
        let record = f.store.prepare_start(request).unwrap();
        let mut worker = std::process::Command::new(env!("CARGO_BIN_EXE_herder_process_worker"));
        worker
            .arg("--store")
            .arg(f.store.root())
            .arg("--execution")
            .arg(&record.execution_ref);
        // Model a service manager's permissive mask in this child only. The
        // parallel test runner and legacy execution keep their existing masks.
        unsafe {
            worker.pre_exec(|| {
                libc::umask(0o002);
                Ok(())
            });
        }
        assert!(worker.status().unwrap().success());
        let completed = f.complete(&record.execution_ref);
        assert_eq!(completed.record.receipt.unwrap().exit_code, Some(0));
        assert_eq!(
            fs::metadata(f.directory.path().join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            expected_mode,
            "native={native}"
        );
    }
}

#[test]
fn native_io_preserves_nonzero_exit_and_separate_stderr() {
    let f = Fixture::new();
    let execution = f.start(f.request(
        "nonzero",
        vec!["/bin/sh", "-c", "printf out; printf err >&2; exit 23"],
        "",
        65536,
    ));
    let result = f.complete(&execution);
    let receipt = result.record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::Exited);
    assert_eq!(receipt.exit_code, Some(23));
    assert_eq!(f.logs(&execution), (b"out".to_vec(), b"err".to_vec()));
}

#[test]
fn native_io_simultaneous_binary_streams_are_drained_and_bounded() {
    let f = Fixture::new();
    let execution = f.start(f.request(
        "flood",
        vec![
            "/bin/sh",
            "-c",
            "/usr/bin/head -c 200000 /dev/zero & /usr/bin/head -c 200000 /dev/zero >&2 & wait",
        ],
        "",
        4096,
    ));
    let result = f.complete(&execution);
    let receipt = result.record.receipt.unwrap();
    assert_eq!(receipt.exit_code, Some(0));
    let (stdout, stderr) = f.logs(&execution);
    assert_eq!(stdout.len() + stderr.len(), 4096);
    let value: Value = serde_json::to_value(receipt).unwrap();
    assert_eq!(value["io_result"]["stdout_bytes"], 200000);
    assert_eq!(value["io_result"]["stderr_bytes"], 200000);
    assert_eq!(value["io_result"]["truncated"], true);
}

#[test]
fn native_io_reopen_and_repeated_launch_preserve_one_effect() {
    let f = Fixture::new();
    let request = f.request(
        "effect",
        vec!["/bin/sh", "-c", "printf x >> marker; printf done"],
        "",
        65536,
    );
    let execution = f.start(request.clone());
    f.complete(&execution);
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
    assert_eq!(fs::read(f.directory.path().join("marker")).unwrap(), b"x");
    assert_eq!(f.logs(&execution).0, b"done");
}

#[test]
fn native_io_missing_program_is_a_launch_failure_without_exit_code() {
    let f = Fixture::new();
    let execution = f.start(f.request("missing", vec!["/does/not/exist/native-exec"], "", 65536));
    let receipt = f.complete(&execution).record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::LaunchFailed);
    assert_eq!(receipt.exit_code, None);
    assert!(receipt.tree_complete);
}

#[test]
fn native_io_sandbox_missing_program_is_launch_failure() {
    let f = Fixture::new();
    let request = f.isolated_request("sandbox-missing", vec!["/does/not/exist/native-exec"]);
    let execution = f.start(request);
    let receipt = f.complete(&execution).record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::LaunchFailed);
    assert_eq!(receipt.exit_code, None);
    assert!(receipt.tree_complete);
}

#[test]
fn native_io_sandbox_legitimate_exit_127_remains_a_program_result() {
    let f = Fixture::new();
    let request = f.isolated_request(
        "sandbox-exit127",
        vec!["/bin/sh", "-c", "printf payload; exit 127"],
    );
    let execution = f.start(request);
    let receipt = f.complete(&execution).record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::Exited);
    assert_eq!(receipt.exit_code, Some(127));
    assert_eq!(f.logs(&execution).0, b"payload");
    assert!(receipt.tree_complete);
}

#[test]
fn native_io_sandbox_missing_interpreter_is_launch_failure() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let mut request = f.isolated_request("sandbox-interpreter", vec!["./script"]);
    let script = request.cwd.join("script");
    fs::write(&script, "#!/does/not/exist/interpreter\nignored\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    request.io.as_mut().unwrap().stdin = "sensitive input".into();
    let execution = f.start(request);
    let receipt = f.complete(&execution).record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::LaunchFailed);
    assert_eq!(receipt.exit_code, None);
    assert!(receipt.tree_complete);
}

#[test]
fn native_io_sandbox_signal_is_distinct_from_legitimate_exit_137() {
    let f = Fixture::new();
    for (key, script, expected_exit, expected_signal) in [
        ("sandbox-exit137", "exit 137", Some(137), None),
        (
            "sandbox-sigkill",
            "kill -KILL $$",
            None,
            Some(libc::SIGKILL),
        ),
    ] {
        let request = f.isolated_request(key, vec!["/bin/sh", "-c", script]);
        let execution = f.start(request);
        let receipt = f.complete(&execution).record.receipt.unwrap();
        assert_eq!(receipt.reason, CompletionReason::Exited);
        assert_eq!(receipt.exit_code, expected_exit, "{key}");
        assert_eq!(receipt.signal, expected_signal, "{key}");
        assert!(receipt.tree_complete);
    }
}
