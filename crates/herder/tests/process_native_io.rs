#![cfg(target_os = "linux")]

use herder::process::{
    CompletionReason, ExecutionLimits, ExecutionSnapshot, ExecutionStore, StartRequest,
    WorkerBackend, unix_millis,
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    thread,
    time::{Duration, Instant},
};

struct Fixture {
    directory: tempfile::TempDir,
    store: ExecutionStore,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir_in(std::env::var_os("HOME").expect("protected test home")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let store =
            ExecutionStore::open(directory.path().join("executions"), "native-io-test").unwrap();
        Self { directory, store }
    }

    fn request(&self, key: &str, argv: Vec<&str>, stdin: &str, cap: u64) -> StartRequest {
        // Deserializing here makes the initial RED an observable missing API,
        // rather than a test coupled to a new implementation's internals.
        serde_json::from_value(json!({
            "principal_ref": "native-io-owner", "session_ref": "workflow:isolated-run",
            "request_key": key, "argv": argv, "cwd": self.directory.path(),
            "deadline_unix_ms": unix_millis().unwrap() + 10_000, "stop_grace_ms": 100,
            "io": {
                "stdin": stdin, "env": {"VISIBLE": "значение"}, "max_output_bytes": cap,
                "expected_uid": unsafe { libc::geteuid() },
                "expected_gid": unsafe { libc::getegid() },
                "isolation": null, "spec_hash": "a".repeat(64)
            }
        }))
        .expect("native process request accepts explicit bounded IO")
    }

    fn start(&self, request: StartRequest) -> String {
        let record = self.store.prepare_start(request).unwrap();
        self.store
            .launch_prepared_with_backend(
                &record.execution_ref,
                Path::new(env!("CARGO_BIN_EXE_herder_process_worker")),
                WorkerBackend::Direct,
            )
            .unwrap();
        record.execution_ref
    }

    fn isolated_request(&self, key: &str, argv: Vec<&str>) -> StartRequest {
        let workspace = self.directory.path().join(key);
        fs::create_dir(&workspace).unwrap();
        fs::set_permissions(&workspace, fs::Permissions::from_mode(0o700)).unwrap();
        let bubblewrap = self.directory.path().join(format!("{key}-bwrap"));
        fs::copy("/usr/bin/bwrap", &bubblewrap).unwrap();
        let mut request = self.request(key, argv, "", 65536);
        request.cwd = workspace.clone();
        request.io.as_mut().unwrap().isolation =
            Some(herder::process::isolation::ProcessIsolation {
                bubblewrap,
                read_only: vec![],
                read_write: vec![workspace],
                deny_network: false,
            });
        request
    }

    fn complete(&self, execution: &str) -> ExecutionSnapshot {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let snapshot = self.store.reconcile(execution).unwrap();
            if snapshot.record.receipt.is_some() && !snapshot.worker_lock_held {
                return snapshot;
            }
            if Instant::now() >= deadline {
                let logs = fs::read_to_string(
                    self.store
                        .execution_directory(execution)
                        .unwrap()
                        .join("supervisor.log"),
                )
                .unwrap_or_default();
                panic!("native process did not finish: {snapshot:?}\nworker log: {logs}");
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn logs(&self, execution: &str) -> (Vec<u8>, Vec<u8>) {
        let directory = self.store.execution_directory(execution).unwrap();
        (
            fs::read(directory.join("stdout.log")).unwrap(),
            fs::read(directory.join("stderr.log")).unwrap(),
        )
    }

    fn kill_isolated_helper(&self, execution: &str) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            assert!(
                Instant::now() < deadline,
                "owned sandbox helper never became observable"
            );
            let record = self.store.status(execution).unwrap().record;
            if let Some(receipt) = record.receipt {
                assert!(receipt.tree_complete && !receipt.process_may_be_running);
                return false;
            }
            let helper = record.observed_members.into_iter().find(|identity| {
                fs::read(format!("/proc/{}/cmdline", identity.pid)).is_ok_and(|bytes| {
                    bytes.split(|byte| *byte == 0).next() == Some(b"/herder-process-launch")
                })
            });
            if let Some(helper) = helper {
                // Pin the recorded birth identity before injecting loss. PID1
                // rejects a guest's kill($PPID), so signal from the owning test.
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, helper.pid, 0) as i32 };
                assert!(fd >= 0, "could not pin owned helper for fault injection");
                assert_eq!(
                    herder::process::capture_process(helper.pid, self.store.node_ref()).unwrap(),
                    helper
                );
                let result = unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        fd,
                        libc::SIGKILL,
                        std::ptr::null::<libc::siginfo_t>(),
                        0,
                    )
                };
                unsafe { libc::close(fd) };
                assert_eq!(result, 0);
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn native_io_delivers_unicode_stdin_and_captures_exact_stdout() {
    let f = Fixture::new();
    let input = "Привет, мир 🌍\nspaces; $(not-a-shell)\n";
    let execution = f.start(f.request("stdin", vec!["/bin/cat"], input, 65536));
    let result = f.complete(&execution);
    assert_eq!(result.record.receipt.unwrap().exit_code, Some(0));
    assert_eq!(f.logs(&execution), (input.as_bytes().to_vec(), Vec::new()));
}

#[test]
fn review_native_isolated_completion_waits_for_background_effect() {
    let f = Fixture::new();
    let request = f.isolated_request("background", vec!["/bin/sh", "-c",
        "(/bin/sleep 0.1; printf completed > background-effect) & exit 7"]);
    let marker = request.cwd.join("background-effect");
    let execution = f.start(request);
    let result = f.complete(&execution);
    assert_eq!(result.record.receipt.unwrap().exit_code, Some(7));
    assert_eq!(fs::read_to_string(marker).unwrap(), "completed",
        "PID 1 must not terminate a surviving descendant on root command exit");
}

#[test]
fn review_native_isolated_helper_rejects_an_expired_deadline_before_the_guest_effect() {
    use std::{io::Read, os::{fd::AsRawFd, unix::{net::UnixStream, process::CommandExt}}};
    let f = Fixture::new();
    let (mut reader, writer) = UnixStream::pair().unwrap();
    reader.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let descriptor = writer.as_raw_fd();
    // Exercise the final helper boundary without the outer worker's earlier
    // timeout check. A delayed namespace setup must never start an expired guest.
    let mut command = herder::process::isolation::base_command(Path::new("/usr/bin/bwrap"), false);
    for path in ["/usr", "/bin", "/lib", "/lib64"] {
        if Path::new(path).exists() { command.args(["--ro-bind", path, path]); }
    }
    command.arg("--bind").arg(f.directory.path()).arg("/work")
        .args(["--ro-bind", env!("CARGO_BIN_EXE_herder_process_worker"), "/herder-process-launch",
            "--chdir", "/work", "--as-pid-1", "--", "/herder-process-launch", "--isolated-child"])
        .arg(descriptor.to_string()).arg((unix_millis().unwrap() - 1).to_string())
        .args(["--", "/usr/bin/touch", "forbidden-effect"]);
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(writer.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = command.output().unwrap();
    drop(command);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let mut receipt = String::new();
    reader.read_to_string(&mut receipt).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&receipt).unwrap(), json!({"event":"deadline_expired"}));
    assert!(!f.directory.path().join("forbidden-effect").exists());
}

#[test]
fn review_native_hash_only_input_is_replay_only() {
    let f = Fixture::new();
    let mut request = f.request("hash-only", vec!["/usr/bin/true"], "", 64);
    let options = request.io.as_mut().unwrap();
    options.env.clear();
    options.input_hash = Some("b".repeat(64));
    assert_eq!(f.store.prepare_start(request).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn review_native_failed_direct_worker_spawn_releases_reservation() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let worker = f.directory.path().join("non-executable-worker");
    fs::write(&worker, "synthetic non-executable").unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o600)).unwrap();
    let limits = ExecutionLimits { per_scope: 1, per_principal: 1, total: 1 };
    let first = f.store.prepare_start_limited(f.request("worker-denied", vec!["/usr/bin/true"], "", 64), limits).unwrap();
    assert!(f.store.launch_prepared_with_backend(&first.execution_ref, &worker, WorkerBackend::Direct).is_err());
    let receipt = f.store.status(&first.execution_ref).unwrap().record.receipt.expect("spawn failure proves no worker was launched");
    assert_eq!(receipt.reason, CompletionReason::LaunchFailed);
    assert!(receipt.tree_complete && !receipt.process_may_be_running);
    let next = f.store.prepare_start_limited(f.request("after-worker-denied", vec!["/usr/bin/true"], "", 64), limits).unwrap();
    f.store.try_cancel_unlaunched(&next.execution_ref).unwrap();
}

#[test]
fn review_native_admission_does_not_reread_retired_execution_history() {
    let f = Fixture::new();
    let limits = ExecutionLimits { per_scope: 1, per_principal: 1, total: 1 };
    let first = f.store.prepare_start_limited(f.request("retired", vec!["/usr/bin/true"], "", 64), limits).unwrap();
    f.store.try_cancel_unlaunched(&first.execution_ref).unwrap();
    let second = f.store.prepare_start_limited(f.request("active", vec!["/usr/bin/true"], "", 64), limits).unwrap();
    // Admission has verified the first receipt and retired its capacity. Make
    // only that historical record unavailable to detect accidental re-reading.
    let directory = f.store.execution_directory(&first.execution_ref).unwrap();
    fs::rename(directory.join("record.json"), directory.join("retained-record.json")).unwrap();
    f.store.try_cancel_unlaunched(&second.execution_ref).unwrap();
    let third = f.store.prepare_start_limited(f.request("next", vec!["/usr/bin/true"], "", 64), limits)
        .expect("capacity reconciliation should inspect active reservations, not all historical records");
    f.store.try_cancel_unlaunched(&third.execution_ref).unwrap();
}

#[test]
fn review_native_legacy_admission_retires_confirmed_capacity_without_native_traffic() {
    let f = Fixture::new();
    let mut first = f.request("legacy-retired", vec!["/usr/bin/true"], "", 64);
    first.io = None;
    let first = f.store.prepare_start(first).unwrap();
    f.store.try_cancel_unlaunched(&first.execution_ref).unwrap();
    let mut second = f.request("legacy-active", vec!["/usr/bin/true"], "", 64);
    second.io = None;
    let second = f.store.prepare_start(second).unwrap();
    // A legacy-only interval must retire proven completions too. A later
    // native admission must not depend on every archived historical record.
    let directory = f.store.execution_directory(&first.execution_ref).unwrap();
    fs::rename(directory.join("record.json"), directory.join("retained-record.json")).unwrap();
    f.store.try_cancel_unlaunched(&second.execution_ref).unwrap();
    let third = f.store.prepare_start_limited(
        f.request("native-after-legacy", vec!["/usr/bin/true"], "", 64),
        ExecutionLimits { per_scope: 1, per_principal: 1, total: 1 },
    ).expect("legacy admissions must keep completed history out of the active reservation index");
    f.store.try_cancel_unlaunched(&third.execution_ref).unwrap();
}

#[test]
fn review_native_terminal_receipt_recovery_retries_private_input_cleanup() {
    let f = Fixture::new();
    let request = f.request("cleanup", vec!["/usr/bin/true"], "synthetic-private-input", 64);
    let record = f.store.prepare_start(request).unwrap();
    let directory = f.store.execution_directory(&record.execution_ref).unwrap();
    let input = fs::read(directory.join("input.json")).unwrap();
    f.store.try_cancel_unlaunched(&record.execution_ref).unwrap();
    fs::write(directory.join("input.json"), input).unwrap();
    let snapshot = f.store.status(&record.execution_ref).unwrap();
    assert!(snapshot.record.receipt.unwrap().tree_complete);
    assert!(!directory.join("input.json").exists());
}

#[test]
fn native_io_argv_does_not_invoke_an_implicit_shell() {
    let f = Fixture::new();
    let literal = "two words; $(touch unexpected) * $VISIBLE";
    let execution = f.start(f.request("argv", vec!["/usr/bin/printf", "%s", literal], "", 65536));
    let result = f.complete(&execution);
    assert_eq!(result.record.receipt.unwrap().exit_code, Some(0));
    assert_eq!(f.logs(&execution).0, literal.as_bytes());
    assert!(!f.directory.path().join("unexpected").exists());
}

#[test]
fn native_io_clears_the_supervisor_environment() {
    let f = Fixture::new();
    let execution = f.start(f.request("environment", vec!["/usr/bin/env"], "", 65536));
    f.complete(&execution);
    assert_eq!(f.logs(&execution).0, "VISIBLE=значение\n".as_bytes());
}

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

#[test]
fn native_io_input_artifact_is_private_bounded_and_not_rewritten_into_records() {
    let f = Fixture::new();
    let input = "private-input-sentinel".repeat(10_000);
    let request = f.request("input-artifact", vec!["/bin/cat"], &input, 32);
    let record = f.store.prepare_start(request.clone()).unwrap();
    let directory = f.store.execution_directory(&record.execution_ref).unwrap();
    let persisted = fs::read_to_string(directory.join("record.json")).unwrap();
    assert!(!persisted.contains("private-input-sentinel"));
    assert!(!persisted.contains("значение"));
    assert!(persisted.len() < 5000);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(directory.join("input.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let mut changed = request.clone();
    changed.io.as_mut().unwrap().stdin.push('x');
    assert_eq!(
        f.store.prepare_start(changed).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(
        f.store.prepare_start(request).unwrap().payload_hash,
        record.payload_hash
    );
    f.store
        .try_cancel_unlaunched(&record.execution_ref)
        .unwrap();
    assert!(!directory.join("input.json").exists());
}

#[test]
fn native_io_invalid_utf8_obeys_the_returned_byte_budget() {
    let f = Fixture::new();
    let execution = f.start(f.request(
        "binary",
        vec![
            "/bin/sh",
            "-c",
            "printf '\\377\\377\\377\\377'; printf '\\376\\376' >&2",
        ],
        "",
        6,
    ));
    f.complete(&execution);
    let output = f.store.read_output(&execution).unwrap();
    assert!(output.stdout.len() + output.stderr.len() <= 6);
    assert_eq!(output.stats.stdout_bytes, 4);
    assert_eq!(output.stats.stderr_bytes, 2);
    assert!(output.stats.truncated);
    assert!(output.stdout.contains('\u{fffd}'));
}

#[test]
fn native_io_capacity_is_durable_and_includes_legacy_executions() {
    let f = Fixture::new();
    let limits = ExecutionLimits {
        per_scope: 1,
        per_principal: 2,
        total: 3,
    };
    let first = f.request("first", vec!["/bin/true"], "", 64);
    let record = f
        .store
        .prepare_start_limited(first.clone(), limits)
        .unwrap();
    assert_eq!(
        f.store
            .prepare_start_limited(first, limits)
            .unwrap()
            .execution_ref,
        record.execution_ref
    );
    let reopened = ExecutionStore::from_existing_root(f.store.root()).unwrap();
    assert_eq!(
        reopened
            .prepare_start_limited(f.request("second", vec!["/bin/true"], "", 64), limits)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    reopened
        .try_cancel_unlaunched(&record.execution_ref)
        .unwrap();
    let mut legacy = f.request("legacy", vec!["/bin/true"], "", 64);
    legacy.io = None;
    let record = reopened.prepare_start(legacy).unwrap();
    assert_eq!(
        reopened
            .prepare_start_limited(f.request("second", vec!["/bin/true"], "", 64), limits)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    reopened
        .try_cancel_unlaunched(&record.execution_ref)
        .unwrap();
    assert!(
        reopened
            .prepare_start_limited(f.request("second", vec!["/bin/true"], "", 64), limits)
            .is_ok()
    );
}

#[test]
fn native_io_timeout_and_cancel_finish_owned_descendants() {
    let f = Fixture::new();
    for (key, cancel, expected) in [
        ("timeout", false, CompletionReason::TimedOut),
        ("cancel", true, CompletionReason::Cancelled),
    ] {
        let marker = f.directory.path().join(format!("{key}.pid"));
        let command = format!("setsid /bin/sh -c 'echo $$ > {key}.pid; exec /bin/sleep 20' & wait");
        let mut request = f.request(
            key,
            vec!["/bin/sh", "-c", &command],
            "",
            64,
        );
        if !cancel {
            request.deadline_unix_ms = Some(unix_millis().unwrap() + 2000);
        }
        let execution = f.start(request);
        let ready_deadline = Instant::now() + Duration::from_secs(3);
        let pid = loop {
            if let Some(pid) = fs::read_to_string(&marker).ok().and_then(|text| text.trim().parse::<u32>().ok()) { break pid; }
            assert!(Instant::now() < ready_deadline, "owned descendant must actually start before testing termination");
            thread::sleep(Duration::from_millis(10));
        };
        let child = herder::process::capture_process(pid, "native-io-test").unwrap();
        if cancel {
            f.store.cancel(&execution).unwrap();
        }
        let receipt = f.complete(&execution).record.receipt.unwrap();
        assert_eq!(receipt.reason, expected);
        assert!(receipt.tree_complete);
        assert!(!receipt.process_may_be_running);
        assert_eq!(herder::process::observe_process(&child), herder::process::ProcessObservation::Gone);
    }
}

#[test]
fn native_io_has_no_new_privileges_and_large_stdin_cannot_block_output() {
    let f = Fixture::new();
    let input = "x".repeat(1024 * 1024);
    let execution = f.start(f.request(
        "pipes",
        vec![
            "/bin/sh",
            "-c",
            "grep '^NoNewPrivs:' /proc/self/status; head -c 100000 /dev/zero; cat >/dev/null",
        ],
        &input,
        128,
    ));
    let receipt = f.complete(&execution).record.receipt.unwrap();
    assert_eq!(receipt.exit_code, Some(0));
    assert!(String::from_utf8_lossy(&f.logs(&execution).0).starts_with("NoNewPrivs:\t1\n"));
    assert!(receipt.io_result.unwrap().stdout_bytes > 100000);
}

#[test]
fn native_io_control_character_stdin_below_limit_survives_private_storage() {
    let f = Fixture::new();
    let input = "\0".repeat(400_000);
    let execution = f.start(f.request("control-input", vec!["/usr/bin/wc", "-c"], &input, 64));
    let receipt = f.complete(&execution).record.receipt.unwrap();
    assert_eq!(receipt.reason, CompletionReason::Exited);
    assert_eq!(receipt.exit_code, Some(0));
    assert_eq!(f.logs(&execution).0, b"400000\n");
}

#[test]
fn native_io_uncertain_start_never_replays_and_keeps_capacity_reserved() {
    let f = Fixture::new();
    let limits = ExecutionLimits {
        per_scope: 1,
        per_principal: 1,
        total: 1,
    };
    let request = f.request(
        "uncertain",
        vec!["/bin/sh", "-c", "printf x >> marker"],
        "",
        64,
    );
    let record = f.store.prepare_start_limited(request, limits).unwrap();
    let directory = f.store.execution_directory(&record.execution_ref).unwrap();
    // Simulate the durable pre-spawn boundary with a lost supervisor. Neither a
    // missing PID nor a missing completion receipt can prove no effect occurred.
    let mut value = serde_json::to_value(record.clone()).unwrap();
    value["state"] = json!("starting");
    fs::write(
        directory.join("record.json"),
        serde_json::to_vec(&value).unwrap(),
    )
    .unwrap();
    fs::write(f.directory.path().join("marker"), b"x").unwrap();
    let reopened = ExecutionStore::from_existing_root(f.store.root()).unwrap();
    let snapshot = reopened
        .launch_prepared_with_backend(
            &record.execution_ref,
            Path::new(env!("CARGO_BIN_EXE_herder_process_worker")),
            WorkerBackend::Direct,
        )
        .unwrap();
    assert_eq!(
        snapshot.observation,
        herder::process::ExecutionObservation::Unknown
    );
    assert_eq!(fs::read(f.directory.path().join("marker")).unwrap(), b"x");
    assert_eq!(
        reopened
            .prepare_start_limited(f.request("another", vec!["/bin/true"], "", 64), limits)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn native_io_interrupted_prepare_without_launch_evidence_does_not_consume_capacity() {
    let f = Fixture::new();
    let abandoned = f
        .store
        .prepare_start(f.request("abandoned", vec!["/bin/true"], "input", 64))
        .unwrap();
    let directory = f
        .store
        .execution_directory(&abandoned.execution_ref)
        .unwrap();
    // The durable directory/input artifact can precede the record commit. A
    // worker cannot admit any command without that committed execution record.
    fs::remove_file(directory.join("record.json")).unwrap();
    let limits = ExecutionLimits {
        per_scope: 1,
        per_principal: 1,
        total: 1,
    };
    assert!(
        f.store
            .prepare_start_limited(f.request("unrelated", vec!["/bin/true"], "", 64), limits)
            .is_ok()
    );
}

#[test]
fn native_io_completed_output_missing_or_short_requires_reconciliation() {
    let f = Fixture::new();
    for (key, remove) in [("missing-output", true), ("short-output", false)] {
        let execution = f.start(f.request(key, vec!["/usr/bin/printf", "four"], "", 64));
        f.complete(&execution);
        assert_eq!(f.store.read_output(&execution).unwrap().stdout, "four");
        let path = f
            .store
            .execution_directory(&execution)
            .unwrap()
            .join("stdout.log");
        if remove {
            fs::remove_file(path).unwrap();
        } else {
            fs::write(path, b"f").unwrap();
        }
        assert_eq!(
            f.store.read_output(&execution).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }
}
