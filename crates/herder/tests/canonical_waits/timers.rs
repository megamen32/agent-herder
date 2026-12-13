use super::*;

#[tokio::test]
async fn timer_recovery_uses_existing_intent_and_never_sends_a_second_wake() {
    let owner = Owner::new("parent");
    let routes = registry(&[&owner]);
    let app = owner.app(routes.clone());
    let first = call(&app, owner.timer("once", past())).await;
    let reference = reference(&first);
    drop(app);
    let restarted = owner.app(routes.clone());
    restarted.reconcile_registered(&identity()).await;
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 1);
    restarted.reconcile_registered(&identity()).await;
    assert_eq!(get(&restarted, &reference).await["status"], "confirmed");
    drop(restarted);
    let again = owner.app(routes);
    again.reconcile_registered(&identity()).await;
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 1);
    assert_eq!(owner.store.wake_count(), 1);
}

#[tokio::test]
async fn busy_slot_is_skipped_but_early_wake_survives_restart() {
    let owner = Owner::new("parent");
    let routes = registry(&[&owner]);
    let app = owner.app(routes.clone());
    let slot = |key, grace_ms| owner.timer(key, catalog::TimerTrigger::Slot { at_ms: 1, grace_ms });
    let early = reference(&call(&app, slot("early", None)).await);
    let hourly = reference(&call(&app, slot("hourly", Some(u64::MAX))).await);
    app.reconcile_registered(&identity()).await;
    assert_eq!(owner.store.wake_count(), 0);
    assert_eq!(get(&app, &early).await["status"], "armed");
    assert_eq!(get(&app, &hourly).await["wait"]["detail"], "slot_skipped");
    drop(app);
    owner.native.set("turn-parent", NativeTurnStatus::Completed);
    let restarted = owner.app(routes);
    restarted.reconcile_registered(&identity()).await;
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 1);
    assert_eq!(get(&restarted, &hourly).await["status"], "cancelled");
}
