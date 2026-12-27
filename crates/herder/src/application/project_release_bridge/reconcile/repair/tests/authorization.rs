#[test]
fn live_coordinator_busy_lock_and_expired_owner_cannot_authorize_repair() {
    let f = Fixture::new();
    let lock = TargetExecutionLock::try_acquire(&f.authority, &f.resource, AUTH).unwrap();
    assert_eq!(
        repair_fixture(&f.config, f.request(), |_| Ok(()), || panic!("busy"))
            .unwrap_err()
            .0,
        "resource_busy"
    );
    drop(lock);
    f.expire();
    assert_eq!(
        repair_fixture(&f.config, f.request(), |_| Ok(()), || panic!("expired"))
            .unwrap_err()
            .0,
        "lease_expired"
    );
    assert!(!f.intent.exists());
    f.assert_binding();
    let mut f = Fixture::new();
    let mut e: Value = serde_json::from_slice(&fs::read(&f.evidence).unwrap()).unwrap();
    e["coordinator"] = json!(identity(std::process::id()));
    private(&f.evidence, &e);
    f.refresh();
    assert_eq!(
        repair_fixture(&f.config, f.request(), |_| Ok(()), || panic!("live"))
            .unwrap_err()
            .0,
        "coordinator_still_live"
    );
    assert!(!f.intent.exists());
    f.assert_binding();
}
#[test]
fn live_lease_is_rechecked_after_durable_intent_before_effect() {
    let f = Fixture::new();
    let observations = Cell::new(0);
    let error = repair_fixture(
        &f.config,
        f.request(),
        |_| {
            observations.set(observations.get() + 1);
            if f.intent.exists() {
                f.expire();
            }
            Ok(())
        },
        || panic!("expired lease must not reach executor"),
    )
    .unwrap_err();
    assert_eq!(error.0, "lease_expired");
    assert!(f.intent.exists());
    f.assert_binding();
    let replay = repair_fixture(
        &f.config,
        f.request(),
        |_| panic!("no retry"),
        || panic!("no retry"),
    )
    .unwrap();
    assert_eq!(replay["status"], "unknown");
}
#[test]
fn foreign_owner_and_stale_pins_fail_before_any_attempt() {
    for mode in ["token", "fence", "owner", "state", "plan"] {
        let mut f = Fixture::new();
        match mode {
            "token" => f.request["proof"]["token"] = json!("f".repeat(64)),
            "fence" => f.request["proof"]["fence"] = json!(123),
            "owner" => f.request["proof"]["owner"]["nativeSessionId"] = json!("foreign"),
            "state" => private(
                &f.evidence.parent().unwrap().join("state.json"),
                &json!({"changed":true}),
            ),
            _ => private(&f.plan, &json!({"changed":true})),
        }
        assert!(
            repair_fixture(
                &f.config,
                f.request(),
                |_| Ok(()),
                || panic!("invalid proof")
            )
            .is_err(),
            "{mode}"
        );
        assert!(!f.intent.exists());
        f.assert_binding();
    }
}
#[test]
fn partial_attempt_and_foreign_target_are_never_replaced() {
    let f = Fixture::new();
    private(&f.intent, &json!({"partial":true}));
    let before = fs::read(&f.intent).unwrap();
    assert_eq!(
        repair_fixture(&f.config, f.request(), |_| Ok(()), || panic!("partial"))
            .unwrap_err()
            .0,
        "repair_attempt_unreadable"
    );
    assert_eq!(fs::read(&f.intent).unwrap(), before);
    f.assert_binding();
    let mut f = Fixture::new();
    f.request["proof"]["deploymentTarget"]["unit"] = json!("foreign.service");
    assert!(
        repair_fixture(
            &f.config,
            f.request(),
            |_| Ok(()),
            || panic!("foreign target")
        )
        .is_err()
    );
    assert!(!f.intent.exists());
    f.assert_binding();
}
#[test]
fn unavailable_runtime_and_short_lease_window_do_not_create_attempts() {
    let f = Fixture::new();
    assert_eq!(
        repair_fixture(
            &f.config,
            f.request(),
            |_| Err(fail("fixture_runtime_changed")),
            || panic!("stale runtime")
        )
        .unwrap_err()
        .0,
        "fixture_runtime_changed"
    );
    assert!(!f.intent.exists());
    f.assert_binding();
    let owner_path = f
        .authority
        .root
        .join("resources")
        .join(&f.resource.0)
        .join("owner.json");
    let mut owner: Value = serde_json::from_slice(&fs::read(&owner_path).unwrap()).unwrap();
    owner["claim"]["expires_at"] = json!(format!(
        "unix-seconds:{}",
        claim::now_seconds().unwrap() + 30
    ));
    private(&owner_path, &owner);
    assert_eq!(
        repair_fixture(&f.config, f.request(), |_| Ok(()), || panic!("short lease"))
            .unwrap_err()
            .0,
        "repair_lease_window_insufficient"
    );
    assert!(!f.intent.exists());
    f.assert_binding();
}
