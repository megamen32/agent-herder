#[test]
fn held_repair_journals_before_effect_and_preserves_original_binding() {
    if isolated_test() {
        return;
    }
    let f = Fixture::new();
    let calls = Cell::new(0);
    let original_state = fs::read(f.evidence.parent().unwrap().join("state.json")).unwrap();
    let reply = repair_fixture(
        &f.config,
        f.request(),
        |_| Ok(()),
        || {
            assert!(f.intent.exists(), "attempt must be durable before effect");
            assert!(
                matches!(TargetExecutionLock::try_acquire(&f.authority,&f.resource,AUTH),
            Err(ref e)if e.kind()==io::ErrorKind::WouldBlock),
                "target lock must span effect"
            );
            calls.set(calls.get() + 1);
            Ok(success())
        },
    )
    .unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(reply["status"], "recorded");
    assert_eq!(reply["bindingResolved"], false);
    let receipt: RepairReceipt =
        read_private(Path::new(reply["receiptPath"].as_str().unwrap()), true).unwrap();
    assert_eq!(receipt.operator, pin(&f.root.join("sealed-bridge")));
    assert_eq!(
        fs::read(f.evidence.parent().unwrap().join("state.json")).unwrap(),
        original_state
    );
    f.assert_binding();
    let replay = repair_fixture(
        &f.config,
        f.request(),
        |_| panic!("replay must not observe or dispatch"),
        || panic!("never redispatch"),
    )
    .unwrap();
    assert_eq!(replay["status"], "recorded");
    assert_eq!(replay["restartAttempted"], false);
    f.assert_binding();
}

#[test]
fn held_repair_replay_with_inherited_lock() {
    if isolated_test() {
        return;
    }
    let f = Fixture::new();
    let mut pipe = [0; 2];
    assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);
    let mut child = -1;
    repair_fixture(
        &f.config,
        f.request(),
        |_| Ok(()),
        || {
            // Reproduce a concurrent fork retaining the lock until the child exits.
            child = unsafe { libc::fork() };
            assert!(child >= 0);
            if child == 0 {
                unsafe {
                    libc::close(pipe[1]);
                    let mut byte = 0u8;
                    libc::read(pipe[0], (&mut byte as *mut u8).cast(), 1);
                    libc::_exit(0);
                }
            }
            Ok(success())
        },
    )
    .unwrap();
    let replay = repair_fixture(
        &f.config,
        f.request(),
        |_| panic!("no replay"),
        || panic!("no replay"),
    );
    unsafe {
        libc::close(pipe[1]);
        libc::waitpid(child, std::ptr::null_mut(), 0);
        libc::close(pipe[0]);
    }
    assert_eq!(replay.unwrap_err().0, "resource_busy");
    let replay = repair_fixture(
        &f.config,
        f.request(),
        |_| panic!("no replay"),
        || panic!("no replay"),
    )
    .unwrap();
    assert_eq!(replay["status"], "recorded");
    assert_eq!(replay["restartAttempted"], false);
}
#[test]
fn attempt_without_ack_is_unknown_and_cannot_be_replayed_or_rekeyed() {
    let mut f = Fixture::new();
    assert_eq!(
        repair_fixture(
            &f.config,
            f.request(),
            |_| Ok(()),
            || Err(fail("fixture_lost_ack"))
        )
        .unwrap_err()
        .0,
        "fixture_lost_ack"
    );
    let replay = repair_fixture(
        &f.config,
        f.request(),
        |_| panic!("no replay"),
        || panic!("no replay"),
    )
    .unwrap();
    assert_eq!(replay["status"], "unknown");
    assert_eq!(replay["restartAttempted"], false);
    let mut e: Value = serde_json::from_slice(&fs::read(&f.evidence).unwrap()).unwrap();
    e["request_key"] = json!("another-key");
    private(&f.evidence, &e);
    f.refresh();
    assert_eq!(
        repair_fixture(&f.config, f.request(), |_| Ok(()), || panic!("no new key"))
            .unwrap_err()
            .0,
        "repair_idempotency_conflict"
    );
    f.assert_binding();
}
