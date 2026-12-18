use super::*;

#[tokio::test]
async fn only_a_stored_admitted_recovery_can_use_the_followup_observation() {
    const KEY: &str = "codex-recovery:old";
    const TASK: &str = "codex-recovery-task:old";
    const INTENT: &str = "codex-recovery-intent:old";
    struct FollowupReader;
    impl NativeSessionReader for FollowupReader {
        async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
            unreachable!()
        }
        async fn recover_admission(
            &self,
            target: &SessionAddress,
            _: &RequestKey,
        ) -> Result<Option<NativeReceipt>, ReadError> {
            Ok(Some(NativeReceipt {
                target: target.clone(),
                native_id: "failed-recovery".into(),
            }))
        }
        async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
            Ok(Observation::Unknown {
                receipt: receipt.clone(),
            })
        }
        async fn reconcile_admitted_recovery(
            &self,
            receipt: &NativeReceipt,
            key: &str,
        ) -> Result<Observation, ReadError> {
            assert_eq!(key, KEY);
            Ok(Observation::Confirmed {
                receipt: receipt.clone(),
            })
        }
    }
    let receipt = NativeReceipt {
        target: address(),
        native_id: "failed-recovery".into(),
    };
    for (state, stored, intent, expected) in [
        ("admitted", true, INTENT, "confirmed"),
        ("unknown", true, INTENT, "unknown"),
        ("dispatching", true, INTENT, "dispatching"),
        ("admitted", false, INTENT, "admitted"),
        ("admitted", true, "ordinary-delivery-intent", "admitted"),
    ] {
        let fixture = Fixture::new("prepared", false);
        let mut db = mutation_connection(&fixture.db);
        db.execute(
            "INSERT INTO tasks(task_id,principal,status,created_at,updated_at)
                    VALUES (?1,'alice','working','created','updated')",
            [TASK],
        )
        .unwrap();
        db.execute("INSERT INTO intents VALUES (?1,?2,'alice','issued',?3,'payload',?4,NULL,'created','updated','retain')",
                   params![intent, TASK, KEY, state]).unwrap();
        if stored {
            let binding = ReceiptBinding {
                intent_id: intent,
                principal: "alice",
                target_ref: "issued",
                request_key: KEY,
                address: &receipt.target,
            };
            herder::application::reconcile::store_native_receipt(
                &mut db, &binding, &receipt, "updated",
            )
            .unwrap();
        }
        let result = fixture
            .authority()
            .reconcile_delivery_task(&identity("alice"), &grants("alice"), TASK, &FollowupReader)
            .await
            .unwrap();
        assert_eq!(
            result,
            if expected == "confirmed" {
                Reconciliation::Confirmed(receipt.clone())
            } else {
                Reconciliation::Unknown
            }
        );
        let actual: String = db
            .query_row(
                "SELECT state FROM intents WHERE intent_id=?1",
                [intent],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn lost_ack_recovers_once_for_unknown_dispatching_and_admitted_without_resend() {
    for state in ["unknown", "dispatching", "admitted"] {
        let fixture = Fixture::new(state, false);
        let reader = fixture.reader(None);
        let authority = fixture.authority();
        let result = authority
            .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
            .await
            .unwrap();
        assert!(matches!(result, Reconciliation::Confirmed(_)));
        let first = fixture.rows();
        assert_eq!(first.0, "confirmed");
        let result: Value = serde_json::from_str(&first.2).unwrap();
        assert_eq!(
            result["structuredContent"]["reconciliation"]["original_result_json"],
            prior_error()
        );
        assert_eq!(
            result["structuredContent"]["reconciliation"]["kind"],
            "native_admission"
        );
        assert_eq!(
            result["structuredContent"]["reconciliation"]["ack_recovered"],
            true
        );
        assert!(!result.to_string().contains("turn_completed"));
        authority
            .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
            .await
            .unwrap();
        assert_eq!(fixture.rows(), first);
        assert_eq!(reader.recover_calls.get(), 1);
        assert_eq!(reader.read_calls.get(), 1);
    }
}

#[tokio::test]
async fn completed_unknown_task_gains_admission_evidence_and_preserves_original_error_bytes() {
    let fixture = Fixture::new("unknown", true);
    let reader = fixture.reader(None);
    assert!(matches!(
        fixture
            .authority()
            .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
            .await
            .unwrap(),
        Reconciliation::Confirmed(_)
    ));
    let task = fixture
        .authority()
        .get_delivery_task(&identity("alice"), &grants("alice"), "task")
        .unwrap()
        .unwrap();
    let wire = serde_json::to_value(task).unwrap();
    assert_eq!(wire["status"], "completed");
    assert_eq!(wire["result"]["structuredContent"]["outcome"], "confirmed");
    assert_eq!(
        wire["result"]["structuredContent"]["reconciliation"]["original_result_json"],
        prior_error()
    );
}

#[tokio::test]
async fn foreign_principal_missing_grant_and_wrong_native_session_cannot_recover() {
    let fixture = Fixture::new("unknown", true);
    let mut reader = fixture.reader(None);
    assert_eq!(
        fixture
            .authority()
            .reconcile_delivery_task(&identity("bob"), &grants("bob"), "task", &reader)
            .await
            .unwrap(),
        Reconciliation::Unknown
    );
    assert!(
        fixture
            .authority()
            .reconcile_delivery_task(&identity("alice"), &[], "task", &reader)
            .await
            .is_err()
    );
    assert_eq!(reader.recover_calls.get(), 0);
    reader.wrong_target = true;
    let before = fixture.rows();
    assert_eq!(
        fixture
            .authority()
            .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
            .await
            .unwrap(),
        Reconciliation::Unknown
    );
    assert_eq!(reader.read_calls.get(), 0);
    assert_eq!(fixture.rows(), before);
}

#[tokio::test]
async fn intent_or_terminal_evidence_changed_during_native_read_fails_the_full_snapshot_cas() {
    for mutation in [
        "UPDATE intents SET payload_hash='changed' WHERE intent_id='intent'",
        "UPDATE intents SET request_key='changed' WHERE intent_id='intent'",
        "UPDATE intents SET principal='bob' WHERE intent_id='intent'",
        "UPDATE intents SET updated_at='changed' WHERE intent_id='intent'",
        "UPDATE intents SET retain_until='changed' WHERE intent_id='intent'",
        "UPDATE intents SET native_receipt='untrusted-concurrent-evidence' WHERE intent_id='intent'",
        "UPDATE tasks SET updated_at='changed' WHERE task_id='task'",
        "UPDATE tasks SET result_json='{\"effect\":\"another-result\"}' WHERE task_id='task'",
    ] {
        let fixture = Fixture::new("unknown", true);
        let reader = fixture.reader(Some(mutation));
        assert_eq!(
            fixture
                .authority()
                .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
                .await
                .unwrap(),
            Reconciliation::Unknown
        );
        let row = fixture.rows();
        assert_eq!(row.0, "unknown");
        assert!(!row.2.contains("native_admission"));
    }
}

#[tokio::test]
async fn human_stop_keeps_its_hold_and_no_new_dispatch_or_wake_is_created() {
    let fixture = Fixture::new("unknown", true);
    fixture
        .execute("INSERT INTO humanstop_holds VALUES ('global','human instruction','held',NULL)");
    let reader = fixture.reader(None);
    assert!(matches!(
        fixture
            .authority()
            .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
            .await
            .unwrap(),
        Reconciliation::Confirmed(_)
    ));
    let db = Connection::open(&fixture.db).unwrap();
    let held: Option<String> = db
        .query_row(
            "SELECT released_at FROM humanstop_holds WHERE scope_ref='global'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(held, None);
    let counts: (u64, u64, u64, u64) = db.query_row(
        "SELECT (SELECT COUNT(*) FROM tasks),(SELECT COUNT(*) FROM intents),(SELECT COUNT(*) FROM humanstop_dispatches),(SELECT COUNT(*) FROM humanstop_interrupts)",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap();
    assert_eq!(counts, (1, 1, 0, 0));
}

#[tokio::test]
async fn lost_ack_finalizes_exact_handoff_and_allows_a_distinct_next_delivery_once() {
    let fixture = Fixture::new("dispatching", false);
    fixture.dispatch("scope-1", "handing_off");
    let control = NextControl::default();
    assert!(!fixture.next_delivery(&control));
    assert_eq!(control.0.get(), 0);
    let reader = fixture.reader(None);
    assert!(matches!(
        fixture
            .authority()
            .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
            .await
            .unwrap(),
        Reconciliation::Confirmed(_)
    ));
    assert_eq!(fixture.dispatch_phase().1, "finished");
    let result: Value = serde_json::from_str(&fixture.rows().2).unwrap();
    assert_eq!(
        result["structuredContent"]["reconciliation"]["original_dispatch_phase"],
        "handing_off"
    );
    assert_eq!(
        result["structuredContent"]["reconciliation"]["dispatch_scope_generation"],
        "scope-1"
    );
    assert!(fixture.next_delivery(&control));
    assert_eq!(control.0.get(), 1);
    assert!(!fixture.next_delivery(&control));
    assert_eq!(control.0.get(), 1);
}

#[tokio::test]
async fn already_confirmed_receipt_repairs_only_its_orphaned_dispatch_without_rewriting_result() {
    let fixture = Fixture::new("unknown", true);
    let reader = fixture.reader(None);
    fixture
        .authority()
        .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &reader)
        .await
        .unwrap();
    // Reconstruct the earlier buggy persisted outcome without a backwards
    // transition through the production dispatch state machine.
    fixture.dispatch("scope-1", "handing_off");
    let before = fixture.rows();
    let verifier = fixture.reader(None);
    assert!(matches!(
        fixture
            .authority()
            .reconcile_delivery_task(&identity("alice"), &grants("alice"), "task", &verifier)
            .await
            .unwrap(),
        Reconciliation::Confirmed(_)
    ));
    assert_eq!(verifier.recover_calls.get(), 0);
    assert_eq!(verifier.read_calls.get(), 1);
    assert_eq!(fixture.rows(), before);
    assert_eq!(fixture.dispatch_phase().1, "finished");
    let control = NextControl::default();
    assert!(fixture.next_delivery(&control));
    assert_eq!(control.0.get(), 1);
}
