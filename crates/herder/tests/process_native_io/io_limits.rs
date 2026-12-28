use super::*;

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
        let mut request = f.request(key, vec!["/bin/sh", "-c", &command], "", 64);
        if !cancel {
            request.deadline_unix_ms = Some(unix_millis().unwrap() + 2000);
        }
        let execution = f.start(request);
        let ready_deadline = Instant::now() + Duration::from_secs(3);
        let pid = loop {
            if let Some(pid) = fs::read_to_string(&marker)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
            {
                break pid;
            }
            assert!(
                Instant::now() < ready_deadline,
                "owned descendant must actually start before testing termination"
            );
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
        assert_eq!(
            herder::process::observe_process(&child),
            herder::process::ProcessObservation::Gone
        );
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
