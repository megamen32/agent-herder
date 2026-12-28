use super::*;

#[tokio::test]
async fn changed_dispatch_or_scope_during_native_read_is_not_finalized() {
    for mutation in [
        "UPDATE humanstop_dispatches SET scope_generation='another-scope' WHERE intent_id='intent'",
        "UPDATE humanstop_dispatches SET updated_at='another-dispatch' WHERE intent_id='intent'",
        "UPDATE humanstop_dispatches SET phase='finished' WHERE intent_id='intent'",
        "UPDATE humanstop_sessions SET scope_generation='scope-2' WHERE session_ref='issued'; UPDATE humanstop_dispatches SET scope_generation='scope-2' WHERE intent_id='intent'",
    ] {
        let fixture = Fixture::new("unknown", true);
        fixture.other_scope();
        fixture.dispatch("scope-1", "handing_off");
        let before = fixture.rows();
        assert_eq!(
            fixture
                .authority()
                .reconcile_delivery_task(
                    &identity("alice"),
                    &grants("alice"),
                    "task",
                    &fixture.reader(Some(mutation))
                )
                .await
                .unwrap(),
            Reconciliation::Unknown
        );
        assert_eq!(fixture.rows(), before);
        let dispatch = fixture.dispatch_phase();
        assert_eq!(
            dispatch.2,
            if mutation.contains("updated_at='another-dispatch'") {
                "another-dispatch"
            } else {
                "handoff-time"
            }
        );
        assert_eq!(
            dispatch.1,
            if mutation.contains("phase='finished'") {
                "finished"
            } else {
                "handing_off"
            }
        );
        let control = NextControl::default();
        assert!(!fixture.next_delivery(&control));
        assert_eq!(control.0.get(), 0);
    }
    for (generation, phase) in [("another-scope", "handing_off"), ("scope-1", "claimed")] {
        let fixture = Fixture::new("unknown", true);
        fixture.other_scope();
        fixture.dispatch(generation, phase);
        let before = fixture.dispatch_phase();
        let reader = fixture.reader(None);
        assert_eq!(
            fixture
                .authority()
                .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
                .await
                .unwrap(),
            Reconciliation::Unknown
        );
        assert_eq!(reader.recover_calls.get(), 0);
        assert_eq!(fixture.dispatch_phase(), before);
    }
}

#[tokio::test]
async fn changed_authority_generation_during_read_cannot_finish_the_original_dispatch() {
    let fixture = Fixture::new("unknown", true);
    fixture.dispatch("scope-1", "handing_off");
    let before = fixture.rows();
    let dispatch = fixture.dispatch_phase();
    let reader = fixture.reader(Some(
        "UPDATE humanstop_authority SET generation='authority-2';
        UPDATE humanstop_sessions SET authority_generation='authority-2'",
    ));
    assert!(
        fixture
            .authority()
            .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
            .await
            .is_err()
    );
    assert_eq!(reader.read_calls.get(), 1);
    assert_eq!(fixture.rows(), before);
    assert_eq!(fixture.dispatch_phase(), dispatch);
    assert!(
        fixture
            .authority()
            .resolve_session_read(
                &identity("alice"),
                &grants("alice"),
                &SessionRef("issued".into()),
                &address().instance
            )
            .is_err()
    );
}

#[tokio::test]
async fn concurrent_human_stop_survives_admission_recovery_and_blocks_new_delivery() {
    let fixture = Fixture::new("unknown", true);
    fixture.dispatch("scope-1", "handing_off");
    let reader = fixture.reader(Some(
        "INSERT INTO humanstop_holds VALUES ('global','human instruction','held',NULL)",
    ));
    assert!(matches!(
        fixture
            .authority()
            .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
            .await
            .unwrap(),
        Reconciliation::Confirmed(_)
    ));
    assert_eq!(fixture.dispatch_phase().1, "finished");
    let control = NextControl::default();
    assert!(!fixture.next_delivery(&control));
    assert_eq!(control.0.get(), 0);
    let held: bool = Connection::open(&fixture.db).unwrap().query_row(
        "SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref='global' AND released_at IS NULL)",
        [], |row| row.get(0)).unwrap();
    assert!(held);
}

#[tokio::test]
async fn another_intents_handoff_remains_unsettled_after_exact_receipt_recovery() {
    let fixture = Fixture::new("unknown", true);
    fixture.dispatch("scope-1", "handing_off");
    fixture.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES ('other-task','bob','working','created','updated');
        INSERT INTO intents VALUES ('other-intent','other-task','bob','issued','other-key','other-payload','unknown',NULL,'created','updated','retain');
        INSERT INTO humanstop_dispatches VALUES ('other-intent','scope-1','handing_off','other-handoff')");
    assert!(matches!(
        fixture
            .authority()
            .reconcile_delivery_task(
                &identity("alice"),
                &grants("alice"),
                "task",
                &fixture.reader(None)
            )
            .await
            .unwrap(),
        Reconciliation::Confirmed(_)
    ));
    let other: (String, String) = Connection::open(&fixture.db)
        .unwrap()
        .query_row(
            "SELECT phase,updated_at FROM humanstop_dispatches WHERE intent_id='other-intent'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(other, ("handing_off".into(), "other-handoff".into()));
    let control = NextControl::default();
    assert!(!fixture.next_delivery(&control));
    assert_eq!(control.0.get(), 0);
}

#[tokio::test]
async fn prepared_rejected_and_corrupt_receipt_are_not_recovered_or_rewritten() {
    for state in ["prepared", "rejected", "unknown"] {
        let fixture = Fixture::new(state, false);
        if state == "unknown" {
            fixture.execute("UPDATE intents SET native_receipt='{bad' WHERE intent_id='intent'");
        }
        let before = fixture.rows();
        let reader = fixture.reader(None);
        assert_eq!(
            fixture
                .authority()
                .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
                .await
                .unwrap(),
            Reconciliation::Unknown
        );
        assert_eq!(reader.recover_calls.get(), 0);
        assert_eq!(fixture.rows(), before);
    }
}
