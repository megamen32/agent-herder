use super::*;

#[tokio::test]
async fn delay_due_is_admitted_once_and_original_request_survives_restart() {
    let owner = Owner::new("parent");
    let routes = registry(&[&owner]);
    let app = owner.app(routes.clone());
    let request = owner.timer(
        "stable-delay",
        catalog::TimerTrigger::Delay { delay_ms: 60_000 },
    );
    let first = call(&app, request.clone()).await;
    assert_eq!(first["status"], "armed");
    assert!(first["due_unix_ms"].is_u64());
    tokio::time::sleep(Duration::from_millis(5)).await;
    let retry = call(&app, request.clone()).await;
    assert_eq!(first, retry);
    drop(app);
    let reopened = owner.app(routes);
    assert_eq!(first, call(&reopened, request).await);
    assert_eq!(owner.native.reads.load(Ordering::SeqCst), 0);
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 0);
    let conflict = call(
        &reopened,
        owner.timer(
            "stable-delay",
            catalog::TimerTrigger::Delay { delay_ms: 60_001 },
        ),
    )
    .await;
    assert_eq!(conflict["code"], "idempotency_conflict");
    let utc = call(&reopened, owner.timer("absolute", past())).await;
    assert_eq!(utc["due_at"], "2020-02-29T00:04:05.006Z");
    let invalid = call(
        &reopened,
        owner.timer(
            "bad-date",
            catalog::TimerTrigger::At {
                at: "2026-02-30T00:00:00Z".into(),
            },
        ),
    )
    .await;
    assert_eq!(invalid["code"], "invalid_timer");
}

#[tokio::test]
async fn cross_owner_wait_captures_exact_turn_and_idle_or_another_turn_never_completes_it() {
    let parent = Owner::new("parent");
    let child = Owner::new("child");
    let routes = registry(&[&parent, &child]);
    let app = parent.app(routes);
    let request = parent.depends("exact", vec![child.session.clone()]);
    let first = call(&app, request.clone()).await;
    let id = reference(&first);
    assert_eq!(first["dependencies"][0]["native_turn_id"], "turn-child");
    *child.native.turn.lock().unwrap() = None;
    app.reconcile_registered(&identity()).await;
    assert_eq!(parent.native.submits.load(Ordering::SeqCst), 0);
    child
        .native
        .set("another-turn", NativeTurnStatus::Completed);
    app.reconcile_registered(&identity()).await;
    assert_eq!(parent.native.submits.load(Ordering::SeqCst), 0);
    let reads = child.native.reads.load(Ordering::SeqCst);
    let retry = call(&app, request).await;
    assert_eq!(retry["dependencies"][0]["native_turn_id"], "turn-child");
    assert_eq!(child.native.reads.load(Ordering::SeqCst), reads);
    child.native.set("turn-child", NativeTurnStatus::Failed);
    app.reconcile_registered(&identity()).await;
    app.reconcile_registered(&identity()).await;
    let completed = get(&app, &id).await;
    assert_eq!(completed["status"], "confirmed");
    assert_eq!(
        completed["dependencies"][0]["completion"]["status"],
        "failed"
    );
    assert_eq!(parent.native.submits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn dependency_humanstop_epoch_survives_release_and_blocks_the_old_wait() {
    let parent = Owner::new("parent");
    let child = Owner::new("child");
    let routes = registry(&[&parent, &child]);
    let app = parent.app(routes.clone());
    let first = call(
        &app,
        parent.depends("before-stop", vec![child.session.clone()]),
    )
    .await;
    let id = reference(&first);
    drop(app);
    child.stop_and_release();
    child.native.set("turn-child", NativeTurnStatus::Completed);
    let restored = parent.app(routes);
    restored.reconcile_registered(&identity()).await;
    assert_eq!(get(&restored, &id).await["status"], "cancelled");
    assert_eq!(parent.native.submits.load(Ordering::SeqCst), 0);
    restored.reconcile_registered(&identity()).await;
    assert_eq!(parent.store.wake_count(), 0);
}

#[tokio::test]
async fn shared_authority_gates_are_deduplicated_and_cycles_are_rejected_atomically() {
    let store = Store::new();
    let a = Owner::in_store(store.clone(), "a", "native-a");
    let b = Owner::in_store(store, "b", "native-b");
    let routes = registry(&[&a, &b]);
    let app_a = a.app(routes.clone());
    let app_b = b.app(routes);
    let first = call(&app_a, a.depends("a-b", vec![b.session.clone()])).await;
    reference(&first);
    let cycle = call(&app_b, b.depends("b-a", vec![a.session.clone()])).await;
    assert_eq!(cycle["code"], "wait_dependency_cycle");
    let self_wait = call(&app_b, b.depends("self", vec![b.session.clone()])).await;
    assert_eq!(self_wait["code"], "wait_dependency_cycle");
    reference(
        &call(
            &app_b,
            b.timer(
                "independent-profile",
                catalog::TimerTrigger::Delay { delay_ms: 60_000 },
            ),
        )
        .await,
    );
    for app in [&app_a, &app_b] {
        let listed = call(
            app,
            catalog::Automation::List {
                session_ref: None,
                cursor: None,
            },
        )
        .await;
        assert_eq!(
            listed["rules"].as_array().unwrap().len(),
            1,
            "shared database list must stay owner scoped"
        );
    }
    b.native.set("turn-b", NativeTurnStatus::Completed);
    // Pinned gates use try_lock. Duplicate acquisition would return Busy and
    // fail the single-admission assertion below; elapsed schema-validation time
    // under parallel tests is not evidence of a gate deadlock.
    app_a.reconcile_registered(&identity()).await;
    app_a.reconcile_registered(&identity()).await;
    assert_eq!(a.native.submits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn foreign_gate_contention_defers_before_intent_then_holds_gate_through_single_handoff() {
    let parent = Owner::new("parent");
    let child = Owner::new("child");
    let app = parent.app(registry(&[&parent, &child]));
    reference(
        &call(
            &app,
            parent.depends("contended", vec![child.session.clone()]),
        )
        .await,
    );
    child.native.set("turn-child", NativeTurnStatus::Completed);
    let m = fs::metadata(&child.store.gate).unwrap();
    let held = acquire_pinned(&child.store.gate, m.dev(), m.ino()).unwrap();
    app.reconcile_registered(&identity()).await;
    assert_eq!(parent.store.wake_count(), 0);
    assert_eq!(parent.native.submits.load(Ordering::SeqCst), 0);
    drop(held);
    parent
        .native
        .must_hold_gates
        .lock()
        .unwrap()
        .push(child.store.gate.clone());
    app.reconcile_registered(&identity()).await;
    app.reconcile_registered(&identity()).await;
    assert_eq!(parent.store.wake_count(), 1);
    assert_eq!(parent.native.submits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn resuming_a_paused_rule_rechecks_dependency_cycle_under_all_owner_gates() {
    let a = Owner::new("a");
    let b = Owner::new("b");
    let routes = registry(&[&a, &b]);
    let app_a = a.app(routes.clone());
    let app_b = b.app(routes);
    let request = a.depends("a-b", vec![b.session.clone()]);
    let first = call(&app_a, request.clone()).await;
    let id = reference(&first);
    let paused = call(
        &app_a,
        catalog::Automation::Pause {
            rule_ref: id.clone(),
            revision: first["revision"].as_u64().unwrap(),
        },
    )
    .await;
    reference(&call(&app_b, b.depends("b-a", vec![a.session.clone()])).await);
    let catalog::Automation::Create { rule, .. } = request else {
        unreachable!()
    };
    let resumed = call(
        &app_a,
        catalog::Automation::Update {
            rule_ref: id.clone(),
            revision: paused["revision"].as_u64().unwrap(),
            rule,
        },
    )
    .await;
    assert_eq!(resumed["code"], "wait_dependency_cycle");
    assert_eq!(get(&app_a, &id).await["status"], "paused");
    assert_eq!(a.native.submits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn pause_delete_and_update_use_stable_revisions_and_delete_keeps_a_tombstone() {
    let owner = Owner::new("parent");
    let app = owner.app(registry(&[&owner]));
    let request = owner.timer("lifecycle", past());
    let first = call(&app, request.clone()).await;
    let id = reference(&first);
    let revision = first["revision"].as_u64().unwrap();
    let paused = call(
        &app,
        catalog::Automation::Pause {
            rule_ref: id.clone(),
            revision,
        },
    )
    .await;
    assert_eq!(paused["status"], "paused");
    assert_eq!(call(&app, request.clone()).await, paused);
    let conflict = call(
        &app,
        catalog::Automation::Delete {
            rule_ref: id.clone(),
            revision,
        },
    )
    .await;
    assert_eq!(conflict["code"], "revision_conflict");
    app.reconcile_registered(&identity()).await;
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 0);
    let revision = paused["revision"].as_u64().unwrap();
    let cancelled = call(
        &app,
        catalog::Automation::Delete {
            rule_ref: id.clone(),
            revision,
        },
    )
    .await;
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(
        call(
            &app,
            catalog::Automation::Delete {
                rule_ref: id,
                revision
            }
        )
        .await,
        cancelled
    );
    assert_eq!(call(&app, request).await, cancelled);
    app.reconcile_registered(&identity()).await;
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 0);
    let listed = call(
        &app,
        catalog::Automation::List {
            session_ref: Some(owner.session.clone()),
            cursor: None,
        },
    )
    .await;
    assert_eq!(listed["complete"], true);
    assert_eq!(listed["rules"].as_array().unwrap().len(), 1);
}
