use super::*;

#[tokio::test]
async fn lost_ack_reconciles_original_key_after_restart_without_resubmission() {
    let owner = Owner::new("parent");
    owner.native.lost_ack.store(true, Ordering::SeqCst);
    owner.native.receipt_ready.store(false, Ordering::SeqCst);
    let routes = registry(&[&owner]);
    let app = owner.app(routes.clone());
    let first = call(&app, owner.timer("lost-ack", past())).await;
    let id = reference(&first);
    app.reconcile_registered(&identity()).await;
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 1);
    assert_eq!(get(&app, &id).await["status"], "delivery_unknown");
    drop(app);
    let restored = owner.app_with_capability(routes, false);
    restored.reconcile_registered(&identity()).await;
    restored.reconcile_registered(&identity()).await;
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 1);
    assert_eq!(owner.store.wake_count(), 1);
    owner.native.receipt_ready.store(true, Ordering::SeqCst);
    restored.reconcile_registered(&identity()).await;
    assert_eq!(get(&restored, &id).await["status"], "confirmed");
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn unsupported_continuation_refuses_new_rules_before_native_reads_and_blocks_existing_new_wake()
 {
    let parent = Owner::new("parent");
    let child = Owner::new("child");
    let routes = registry(&[&parent, &child]);
    let supported = parent.app(routes.clone());
    let pending = call(&supported, parent.timer("before-downgrade", past())).await;
    let id = reference(&pending);
    drop(supported);
    let blocked = parent.app_with_capability(routes, false);
    for request in [
        parent.timer("new-timer", past()),
        parent.depends("new-session-wait", vec![child.session.clone()]),
    ] {
        assert_eq!(
            call(&blocked, request).await["code"],
            "automatic_continuation_unsupported"
        );
    }
    assert_eq!(child.native.reads.load(Ordering::SeqCst), 0);
    blocked.reconcile_registered(&identity()).await;
    let saved = get(&blocked, &id).await;
    assert_eq!(saved["status"], "failed");
    assert_eq!(saved["automatic_continuation"], false);
    assert_eq!(
        saved["wait"]["detail"],
        "automatic_continuation_unsupported"
    );
    assert!(saved["wait"]["completed_at"].is_string());
    assert!(saved["instruction"].is_null());
    blocked.reconcile_registered(&identity()).await;
    assert_eq!(get(&blocked, &id).await, saved);
    let retry = call(&blocked, parent.timer("before-downgrade", past())).await;
    assert_eq!(retry["code"], "automatic_continuation_unsupported");
    assert_eq!(retry["effect"], "none");
    assert_eq!(get(&blocked, &id).await, saved);
    let listed = call(
        &blocked,
        catalog::Automation::List {
            session_ref: Some(parent.session.clone()),
            cursor: None,
        },
    )
    .await;
    assert_eq!(listed["rules"].as_array().unwrap().len(), 1);
    assert_eq!(parent.store.wake_count(), 0);
    assert_eq!(parent.native.submits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn rejected_wake_blocks_autopilot_until_explicit_delete_and_never_resubmits() {
    let owner = Owner::new("parent");
    owner.native.reject_submit.store(true, Ordering::SeqCst);
    let app = owner.app(registry(&[&owner]));
    let first = call(&app, owner.timer("rejected", past())).await;
    let id = reference(&first);
    app.reconcile_registered(&identity()).await;
    let rejected = get(&app, &id).await;
    assert_eq!(rejected["status"], "rejected");
    let status = || catalog::Automation::WaitStatus {
        harness: "fixture-harness".into(),
        native_session_id: "parent".into(),
        node_ref: Some("node".into()),
    };
    assert_eq!(call(&app, status()).await["blocked"], true);
    app.reconcile_registered(&identity()).await;
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 1);
    let deleted = call(
        &app,
        catalog::Automation::Delete {
            rule_ref: id,
            revision: rejected["revision"].as_u64().unwrap(),
        },
    )
    .await;
    assert_eq!(deleted["status"], "cancelled");
    assert_eq!(call(&app, status()).await["blocked"], false);
    app.reconcile_registered(&identity()).await;
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mapping_is_read_only_under_stop_and_dependency_acl_is_rechecked() {
    let parent = Owner::new("parent");
    let child = Owner::new("child");
    let routes = registry(&[&parent, &child]);
    let app = parent.app(routes.clone());
    let first = call(&app, parent.depends("acl", vec![child.session.clone()])).await;
    reference(&first);
    child.policy.revoked.store(true, Ordering::SeqCst);
    child.native.set("turn-child", NativeTurnStatus::Completed);
    app.reconcile_registered(&identity()).await;
    assert_eq!(parent.native.submits.load(Ordering::SeqCst), 0);
    parent
        .store
        .authority()
        .stop(
            &identity(),
            &Owner::grants_for(&parent.instance),
            "global",
            "fixture",
            "now",
        )
        .unwrap();
    let mapped = routes
        .resolve_native(&identity(), "fixture-harness", "parent", Some("node"))
        .unwrap();
    assert_eq!(mapped["session_ref"], parent.session);
    assert_eq!(parent.native.reads.load(Ordering::SeqCst), 0);
    let status = call(
        &app,
        catalog::Automation::WaitStatus {
            harness: "fixture-harness".into(),
            native_session_id: "parent".into(),
            node_ref: Some("node".into()),
        },
    )
    .await;
    assert_eq!(status["blocked"], true);
}

#[tokio::test]
async fn native_mapping_ambiguity_and_invalid_dependency_sets_fail_closed() {
    let a = Owner::in_store(Store::new(), "a", "same-native");
    let b = Owner::in_store(Store::new(), "b", "same-native");
    let routes = registry(&[&a, &b]);
    assert_eq!(
        routes.resolve_native(&identity(), "fixture-harness", "same-native", Some("node")),
        Err("ambiguous_native_session")
    );
    let app = a.app(routes);
    let too_many = call(
        &app,
        a.depends(
            "too-many",
            (0..33).map(|i| format!("session-{i}")).collect(),
        ),
    )
    .await;
    assert_eq!(too_many["code"], "invalid_dependencies");
    let duplicate = call(
        &app,
        a.depends("duplicate", vec![b.session.clone(), b.session.clone()]),
    )
    .await;
    assert_eq!(duplicate["code"], "invalid_dependencies");
    *b.native.turn.lock().unwrap() = None;
    let idle = call(&app, a.depends("idle", vec![b.session.clone()])).await;
    assert_eq!(idle["code"], "completion_identity_unavailable");
    assert_eq!(a.store.wake_count(), 0);
}

struct SlowTick {
    delay: Duration,
    calls: AtomicUsize,
    active: AtomicUsize,
    max_active: AtomicUsize,
}
impl AutomationTick for SlowTick {
    fn tick<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(active, Ordering::SeqCst);
            let delay = self.delay;
            tokio::task::spawn_blocking(move || std::thread::sleep(delay))
                .await
                .unwrap();
            self.active.fetch_sub(1, Ordering::SeqCst);
        })
    }
}
#[tokio::test]
async fn one_coordinator_keeps_slow_owner_ticks_separate_without_overlap() {
    let slow = Arc::new(SlowTick {
        delay: Duration::from_millis(2400),
        calls: AtomicUsize::new(0),
        active: AtomicUsize::new(0),
        max_active: AtomicUsize::new(0),
    });
    let fast = Arc::new(SlowTick {
        delay: Duration::from_millis(1),
        calls: AtomicUsize::new(0),
        active: AtomicUsize::new(0),
        max_active: AtomicUsize::new(0),
    });
    automation_driver::start(vec![
        AutomationOwner::new(identity(), vec![slow.clone()]),
        AutomationOwner::new(identity(), vec![fast.clone()]),
    ])
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while fast.calls.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(fast.calls.load(Ordering::SeqCst) >= 2);
    assert_eq!(slow.calls.load(Ordering::SeqCst), 1);
    assert_eq!(slow.max_active.load(Ordering::SeqCst), 1);
}
