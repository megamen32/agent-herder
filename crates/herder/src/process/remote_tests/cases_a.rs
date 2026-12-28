#[test]
fn lost_start_ack_reconnects_exact_handle_without_second_start() {
    let f = Fixture::new();
    let mut t = f.transport();
    t.lose_start_ack = true;
    let mut record = f.record.clone();
    let mut state = f.state();
    let mut hooks = Hooks::default();
    assert!(tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, true).is_err());
    assert_eq!(t.starts, 1);
    assert!(load_state(&f.store, &record).unwrap().start_dispatched);
    // New controller instance, original remote command still running.
    let mut reloaded = load_state(&f.store, &record).unwrap();
    assert!(
        !tick(
            &f.store,
            &mut record,
            &mut reloaded,
            &mut hooks,
            &mut t,
            false
        )
        .unwrap()
    );
    assert_eq!(t.starts, 1);
    assert_eq!(hooks.renew, 1);
    assert!(record.process.is_none());
    t.terminal = true;
    assert!(
        tick(
            &f.store,
            &mut record,
            &mut reloaded,
            &mut hooks,
            &mut t,
            false
        )
        .unwrap()
    );
    assert_eq!(record.node_ref, "controller-node");
    assert_eq!(record.receipt.as_ref().unwrap().node_ref, "executor-node");
    assert_eq!(hooks.terminal, 1);
    assert_eq!(t.starts, 1);
    f.store
        .acknowledge_finalization(&record.execution_ref, record.receipt.as_ref().unwrap())
        .unwrap();
    assert!(
        remote_terminal_observed_at(
            &record,
            &f.store.execution_directory(&record.execution_ref).unwrap()
        )
        .unwrap()
        .is_some()
    );
}

#[test]
fn partition_never_renews_or_repeats_start() {
    let f = Fixture::new();
    let mut t = f.transport();
    let mut record = f.record.clone();
    let mut state = f.state();
    let mut hooks = Hooks::default();
    assert!(!tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, true).unwrap());
    t.unavailable = true;
    for _ in 0..3 {
        assert!(tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, false).is_err());
    }
    assert_eq!(t.starts, 1);
    assert_eq!(hooks.renew, 0);
    assert_eq!(hooks.before, 1);
    assert!(record.receipt.is_none());
    assert!(state.start_dispatched);
}

#[test]
fn expired_claim_before_dispatch_cancels_preparation_without_effect() {
    let f = Fixture::new();
    let mut t = f.transport();
    let mut record = f.record.clone();
    let mut state = f.state();
    let mut hooks = Hooks {
        deny: true,
        ..Hooks::default()
    };
    assert!(tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, true).unwrap());
    assert_eq!(t.starts, 0);
    assert!(!state.start_dispatched);
    assert_eq!(hooks.terminal, 1);
    assert_eq!(record.receipt.unwrap().reason, CompletionReason::Cancelled);
}

#[test]
fn expired_claim_after_dispatch_requests_exact_cancel_without_resurrection() {
    let f = Fixture::new();
    let mut t = f.transport();
    let mut record = f.record.clone();
    let mut state = f.state();
    let mut hooks = Hooks::default();
    assert!(!tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, true).unwrap());
    hooks.deny = true;
    assert!(tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, false).unwrap());
    assert_eq!(t.starts, 1);
    assert_eq!(hooks.before, 1);
    assert_eq!(hooks.renew, 1);
    assert!(
        f.store
            .cancellation_requested(&record.execution_ref)
            .unwrap()
    );
}

#[test]
fn resumed_controller_cannot_launch_an_unattempted_command() {
    let f = Fixture::new();
    let mut t = f.transport();
    let mut record = f.record.clone();
    let mut state = f.state();
    let mut hooks = Hooks::default();
    assert!(tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, false).unwrap());
    assert_eq!(t.starts, 0);
    assert_eq!(hooks.before, 0);
    assert_eq!(t.calls, vec!["prepare", "cancel"]);
}

#[test]
fn prepare_ack_loss_recovers_original_handle_without_admitting_a_command() {
    let f = Fixture::new();
    let mut t = f.transport();
    let expected = t.handle.clone();
    t.lose_prepare_ack = true;
    let mut record = f.record.clone();
    let mut state = f.state();
    let mut hooks = Hooks::default();
    save_state(&f.store, &record, &state).unwrap();
    assert!(tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, true).is_err());
    let mut reloaded = load_state(&f.store, &record).unwrap();
    assert!(reloaded.handle.is_none());
    assert!(
        tick(
            &f.store,
            &mut record,
            &mut reloaded,
            &mut hooks,
            &mut t,
            false
        )
        .unwrap()
    );
    assert_eq!(reloaded.handle, Some(expected));
    assert_eq!(t.starts, 0);
    assert_eq!(hooks.before, 0);
    assert_eq!(t.calls, vec!["prepare", "prepare", "cancel"]);
}

#[test]
fn response_substitution_does_not_renew_or_overwrite_saved_handle() {
    let f = Fixture::new();
    let mut t = f.transport();
    let mut record = f.record.clone();
    let mut state = f.state();
    let mut hooks = Hooks::default();
    assert!(!tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, true).unwrap());
    let path = f
        .store
        .execution_directory(&record.execution_ref)
        .unwrap()
        .join("remote-control.json");
    let before = fs::read(&path).unwrap();
    t.changed_node = true;
    assert!(tick(&f.store, &mut record, &mut state, &mut hooks, &mut t, false).is_err());
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(hooks.renew, 0);
    assert_eq!(t.starts, 1);
}

