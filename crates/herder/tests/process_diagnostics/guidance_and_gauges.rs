#[test]
fn next_actions_never_suggest_resend_or_finalization_without_completion_proof() {
    let f = Fixture::new();
    let call = |snapshot: &ExecutionSnapshot, context| {
        process_diagnostics::observe(
            &f.store,
            snapshot,
            &f.config,
            &PrincipalId("alice".into()),
            &[],
            context,
            process::unix_millis().unwrap(),
        )
        .next_action
    };
    let mut snapshot = f.snapshot();
    assert_eq!(call(&snapshot, context("armed")), NextAction::EndTurn);
    let mut wait = context("armed");
    wait.hold_active = Some(true);
    assert_eq!(call(&snapshot, wait), NextAction::StopHold);
    assert_eq!(
        call(&snapshot, context("paused")),
        NextAction::ExplicitResumeOrDelete
    );
    assert_eq!(
        call(&snapshot, context("cancelled")),
        NextAction::ReconcileOriginal
    );
    snapshot.record.state = ExecutionState::Unknown;
    snapshot.observation = ExecutionObservation::Unknown;
    snapshot.record.receipt = Some(f.receipt(false));
    snapshot.record.finalization_pending = true;
    assert_eq!(
        call(&snapshot, context("cancelled")),
        NextAction::NoResendUnknown
    );
    snapshot.record.state = ExecutionState::Finished;
    snapshot.observation = ExecutionObservation::Terminal;
    snapshot.record.receipt = Some(f.receipt(true));
    assert_eq!(
        call(&snapshot, context("cancelled")),
        NextAction::FinalizeClaim
    );
    snapshot.record.finalization_pending = false;
    assert_eq!(call(&snapshot, context("cancelled")), NextAction::None);
    assert_eq!(
        call(&snapshot, context("confirmed")),
        NextAction::InspectReceipt
    );
    let mut wait = context("armed");
    wait.intent_state = Ok(Some("unknown"));
    assert_eq!(call(&snapshot, wait), NextAction::NoResendUnknown);
    wait.intent_state = Err(());
    assert_eq!(call(&snapshot, wait), NextAction::NoResendUnknown);
    wait.intent_state = Ok(Some("dispatching"));
    assert_eq!(call(&snapshot, wait), NextAction::ReconcileOriginal);
    wait.intent_state = Ok(None);
    wait.native_idle_blocked = Some(true);
    assert_eq!(call(&snapshot, wait), NextAction::WaitNativeIdle);
}

#[test]
fn list_gauges_are_bounded_to_returned_snapshots_and_do_not_invent_lifetime_totals() {
    let f = Fixture::new();
    f.hooks().tick(&f.record).unwrap();
    let entry =
        json!({"diagnostics": f.observe(),"wait":{"phase":"armed"},"execution":f.snapshot()});
    let items = vec![entry; process_diagnostics::MAX_DIAGNOSTIC_SAMPLES + 1];
    let gauges = process_diagnostics::list_gauges(&items, true);
    assert_eq!(gauges.sampled, 256);
    assert_eq!(gauges.recorded_renewal_attempts, Some(256));
    assert_eq!(gauges.lifetime_renewal_attempts, None);
    assert_eq!(gauges.lifetime_delivery_admitted, None);
    assert_eq!(gauges.lifetime_delivery_deduplicated, None);
    assert_eq!(gauges.waits_pending, 256);
    assert!(gauges.oldest_pending_created_at_unix_ms.is_some());
    assert!(!gauges.oldest_pending_complete);
    assert!(gauges.truncated);
    assert!(!gauges.complete);
    assert!(!process_diagnostics::list_gauges(&items[..1], false).complete);
    let single = process_diagnostics::list_gauges(&items[..1], true);
    assert!(single.oldest_pending_complete);
    let missing =
        process_diagnostics::list_gauges(&[json!({"rule_ref":"legacy-without-diagnostics"})], true);
    assert_eq!(missing.unavailable, 1);
    assert_eq!(missing.recorded_renewal_attempts, None);
    assert!(!missing.complete);
}
