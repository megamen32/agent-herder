use super::*;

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

fn until(f: &Fixture, reference: &str, ready: impl Fn(&ExecutionSnapshot) -> bool) -> ExecutionSnapshot {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = f.store.status(reference).unwrap();
        if ready(&snapshot) {
            return snapshot;
        }
        assert!(Instant::now() < deadline, "{snapshot:?}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Every restart of herder kills the supervisors of the commands that run. Their
/// outcome stays unknown for good, but a dead command may not hold a place for good:
/// after eight such restarts no workflow could start a program any more (29.12).
#[test]
fn native_io_a_dead_supervisor_gives_its_place_back_once_its_processes_are_gone() {
    let f = Fixture::new();
    let limits = ExecutionLimits { per_scope: 1, per_principal: 1, total: 1 };
    let lost = f.start(f.request("lost", vec!["/bin/sleep", "600"], "", 64));
    let running = until(&f, &lost, |s| {
        s.record.state == herder::process::ExecutionState::Running && s.record.process.is_some()
    });
    let kill = |process: &herder::process::ProcessIdentity| {
        assert_eq!(unsafe { libc::kill(process.pid as i32, libc::SIGKILL) }, 0)
    };
    let next = || f.store.prepare_start_limited(f.request("next", vec!["/bin/true"], "", 64), limits);

    kill(running.record.worker.as_ref().unwrap());
    until(&f, &lost, |s| !s.worker_lock_held);
    // The command itself still runs: its place stays taken.
    assert_eq!(next().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);

    kill(running.record.process.as_ref().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    while next().is_err() {
        assert!(Instant::now() < deadline, "the dead command still holds its place");
        thread::sleep(Duration::from_millis(50));
    }
    // Free is only the place: the outcome is still unknown and nothing runs again.
    assert!(f.store.status(&lost).unwrap().record.receipt.is_none());
}
