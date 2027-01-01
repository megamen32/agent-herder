use super::*;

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
    let request = f.isolated_request(
        "background",
        vec![
            "/bin/sh",
            "-c",
            "(/bin/sleep 0.1; printf completed > background-effect) & exit 7",
        ],
    );
    let marker = request.cwd.join("background-effect");
    let execution = f.start(request);
    let result = f.complete(&execution);
    assert_eq!(result.record.receipt.unwrap().exit_code, Some(7));
    assert_eq!(
        fs::read_to_string(marker).unwrap(),
        "completed",
        "PID 1 must not terminate a surviving descendant on root command exit"
    );
}

#[test]
fn review_native_isolated_helper_rejects_an_expired_deadline_before_the_guest_effect() {
    use std::{
        io::Read,
        os::{
            fd::AsRawFd,
            unix::{net::UnixStream, process::CommandExt},
        },
    };
    let f = Fixture::new();
    let (mut reader, writer) = UnixStream::pair().unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let descriptor = writer.as_raw_fd();
    // Exercise the final helper boundary without the outer worker's earlier
    // timeout check. A delayed namespace setup must never start an expired guest.
    let mut command = herder::process::isolation::base_command(Path::new("/usr/bin/bwrap"), false);
    for path in ["/usr", "/bin", "/lib", "/lib64"] {
        if Path::new(path).exists() {
            command.args(["--ro-bind", path, path]);
        }
    }
    command
        .arg("--bind")
        .arg(f.directory.path())
        .arg("/work")
        .args([
            "--ro-bind",
            env!("CARGO_BIN_EXE_herder_process_worker"),
            "/herder-process-launch",
            "--chdir",
            "/work",
            "--as-pid-1",
            "--",
            "/herder-process-launch",
            "--isolated-child",
        ])
        .arg(descriptor.to_string())
        .arg((unix_millis().unwrap() - 1).to_string())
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
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut receipt = String::new();
    reader.read_to_string(&mut receipt).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&receipt).unwrap(),
        json!({"event":"deadline_expired"})
    );
    assert!(!f.directory.path().join("forbidden-effect").exists());
}

#[test]
fn review_native_hash_only_input_is_replay_only() {
    let f = Fixture::new();
    let mut request = f.request("hash-only", vec!["/usr/bin/true"], "", 64);
    let options = request.io.as_mut().unwrap();
    options.env.clear();
    options.input_hash = Some("b".repeat(64));
    assert_eq!(
        f.store.prepare_start(request).unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );
}

#[test]
fn review_native_failed_direct_worker_spawn_releases_reservation() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let worker = f.directory.path().join("non-executable-worker");
    fs::write(&worker, "synthetic non-executable").unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o600)).unwrap();
    let limits = ExecutionLimits {
        per_scope: 1,
        per_principal: 1,
        total: 1,
    };
    let first = f
        .store
        .prepare_start_limited(
            f.request("worker-denied", vec!["/usr/bin/true"], "", 64),
            limits,
        )
        .unwrap();
    assert!(
        f.store
            .launch_prepared_with_backend(&first.execution_ref, &worker, WorkerBackend::Direct)
            .is_err()
    );
    let receipt = f
        .store
        .status(&first.execution_ref)
        .unwrap()
        .record
        .receipt
        .expect("spawn failure proves no worker was launched");
    assert_eq!(receipt.reason, CompletionReason::LaunchFailed);
    assert!(receipt.tree_complete && !receipt.process_may_be_running);
    let next = f
        .store
        .prepare_start_limited(
            f.request("after-worker-denied", vec!["/usr/bin/true"], "", 64),
            limits,
        )
        .unwrap();
    f.store.try_cancel_unlaunched(&next.execution_ref).unwrap();
}

#[test]
fn review_native_admission_does_not_reread_retired_execution_history() {
    let f = Fixture::new();
    let limits = ExecutionLimits {
        per_scope: 1,
        per_principal: 1,
        total: 1,
    };
    let first = f
        .store
        .prepare_start_limited(f.request("retired", vec!["/usr/bin/true"], "", 64), limits)
        .unwrap();
    f.store.try_cancel_unlaunched(&first.execution_ref).unwrap();
    let second = f
        .store
        .prepare_start_limited(f.request("active", vec!["/usr/bin/true"], "", 64), limits)
        .unwrap();
    // Admission has verified the first receipt and retired its capacity. Make
    // only that historical record unavailable to detect accidental re-reading.
    let directory = f.store.execution_directory(&first.execution_ref).unwrap();
    fs::rename(
        directory.join("record.json"),
        directory.join("retained-record.json"),
    )
    .unwrap();
    f.store
        .try_cancel_unlaunched(&second.execution_ref)
        .unwrap();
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
    fs::rename(
        directory.join("record.json"),
        directory.join("retained-record.json"),
    )
    .unwrap();
    f.store
        .try_cancel_unlaunched(&second.execution_ref)
        .unwrap();
    let third = f
        .store
        .prepare_start_limited(
            f.request("native-after-legacy", vec!["/usr/bin/true"], "", 64),
            ExecutionLimits {
                per_scope: 1,
                per_principal: 1,
                total: 1,
            },
        )
        .expect(
            "legacy admissions must keep completed history out of the active reservation index",
        );
    f.store.try_cancel_unlaunched(&third.execution_ref).unwrap();
}

#[test]
fn review_native_terminal_receipt_recovery_retries_private_input_cleanup() {
    let f = Fixture::new();
    let request = f.request(
        "cleanup",
        vec!["/usr/bin/true"],
        "synthetic-private-input",
        64,
    );
    let record = f.store.prepare_start(request).unwrap();
    let directory = f.store.execution_directory(&record.execution_ref).unwrap();
    let input = fs::read(directory.join("input.json")).unwrap();
    f.store
        .try_cancel_unlaunched(&record.execution_ref)
        .unwrap();
    fs::write(directory.join("input.json"), &input).unwrap();
    let read_only = f.store.status_read_only(&record.execution_ref).unwrap();
    assert!(read_only.record.receipt.unwrap().tree_complete);
    assert_eq!(fs::read(directory.join("input.json")).unwrap(), input,
        "an observational projection must not run terminal retention cleanup");
    let snapshot = f.store.status(&record.execution_ref).unwrap();
    assert!(snapshot.record.receipt.unwrap().tree_complete);
    assert!(!directory.join("input.json").exists(), "ordinary status still recovers cleanup");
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
