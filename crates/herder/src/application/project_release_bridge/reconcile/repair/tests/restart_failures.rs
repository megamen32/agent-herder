#[test]
fn unsuccessful_restart_receipt_never_resolves_or_redispatches() {
    let f = Fixture::new();
    let reply = repair_fixture(
        &f.config,
        f.request(),
        |_| Ok(()),
        || {
            let mut outcome = success();
            outcome.exit_code = Some(1);
            Ok(outcome)
        },
    )
    .unwrap();
    let receipt: RepairReceipt =
        read_private(Path::new(reply["receiptPath"].as_str().unwrap()), true).unwrap();
    assert_eq!(receipt.systemctl.exit_code, Some(1));
    assert_eq!(reply["bindingResolved"], false);
    f.assert_binding();
    let replay = repair_fixture(
        &f.config,
        f.request(),
        |_| panic!("no retry"),
        || panic!("no retry"),
    )
    .unwrap();
    assert_eq!(replay["restartAttempted"], false);
}

#[test]
fn fully_owned_foreign_service_guard_cannot_restart_the_fixed_ts_service() {
    let f = Fixture::with_target("foreign.service");
    let calls = Cell::new(0);
    let result = repair_fixture(
        &f.config,
        f.request(),
        |_| Ok(()),
        || {
            calls.set(calls.get() + 1);
            Ok(success())
        },
    );
    assert_eq!(result.unwrap_err().0, "repair_target_mismatch");
    assert_eq!(calls.get(), 0);
    assert!(!f.intent.exists());
    f.assert_binding();
}

#[test]
fn operator_observation_failure_cannot_create_attempt_or_reach_executor() {
    let f = Fixture::new();
    let result = super::repair_with(
        &f.config,
        f.request(),
        |_| Ok(()),
        || Err(fail("fixture_operator_unavailable")),
        || panic!("missing operator identity must not reach executor"),
    );
    assert_eq!(result.unwrap_err().0, "fixture_operator_unavailable");
    assert!(!f.intent.exists());
    f.assert_binding();
}
