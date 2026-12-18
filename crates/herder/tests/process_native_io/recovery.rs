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
