use super::*;

#[test]
fn legacy_pending_root_reports_working_only_for_the_exact_dispatch() {
    let fixture = Fixture::new("dispatching", false);
    let instance = address().instance;
    let target = serde_json::to_string(&instance).unwrap();
    let record = json!({
        "kind":"fresh_create_prompt_v1", "instance":instance, "session_ref":null,
        "delivery_task":null, "root_intent_id":"intent", "payload_hash":"exact-payload",
        "result":{"isError":true,"structuredContent":{"create":{"effect":"unknown"}}}
    });
    let db = mutation_connection(&fixture.db);
    db.execute(
        "UPDATE intents SET target=?1 WHERE intent_id='intent'",
        [&target],
    )
    .unwrap();
    db.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at,result_json) VALUES ('aggregate','alice','completed','created','updated',?1)",
        [record.to_string()]).unwrap();
    let read = || {
        let task = fixture
            .authority()
            .get_create_task(&identity("alice"), &combined_grants(), "aggregate")
            .unwrap()
            .unwrap();
        serde_json::to_value(task).unwrap()["status"].clone()
    };
    assert_eq!(read(), "working");
    db.execute(
        "UPDATE intents SET payload_hash='other' WHERE intent_id='intent'",
        [],
    )
    .unwrap();
    assert_eq!(read(), "completed");
}

#[tokio::test]
async fn workflow_receipt_reconciles_original_task_before_returning_native_turn() {
    use herder::{
        application::scoped_stop::mcp_deliver::ScopedDeliverApplication,
        mcp::{
            catalog::{Deliver, Request},
            transport::ApplicationPort,
        },
    };
    let (fixture, task, _) = canonical_receipt_fixture(false);
    let native = Arc::new(CombinedReader {
        key: "original-key".into(),
        reads: 0.into(),
    });
    let application = ScopedDeliverApplication::new(
        Arc::new(fixture.authority()),
        address().instance,
        grants("alice"),
        native.clone(),
        Arc::new(ReceiptReadOnlyNative),
        "retain".into(),
    )
    .unwrap();
    let result = application
        .call(
            &identity("alice"),
            Request::Deliver(Deliver::Receipt {
                reconcile: true,
                session_ref: "issued".into(),
                request_key: "original-key".into(),
            }),
        )
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(result["task_ref"], task);
    assert_eq!(result["state"], "confirmed");
    assert_eq!(result["native_receipt"]["native_id"], "native-message-7");
    assert_eq!(native.reads.load(Ordering::SeqCst), 1);
}

#[test]
fn admitted_recovery_rechecks_transient_readback_without_waiting_for_discovery() {
    use herder::application::scoped_stop::task_reconcile::{
        ScopedReceiptReconciler, TaskReconciler,
    };
    use std::{fs::File, sync::Mutex};

    #[derive(Clone, Copy, Debug)]
    enum Readback {
        PendingOnce,
        BusyOnce,
        AlwaysPending,
        Rejected,
    }

    struct RetryReader {
        key: String,
        expected: NativeReceipt,
        gate: PathBuf,
        mode: Readback,
        reads: AtomicUsize,
        held_gate: Mutex<Option<File>>,
    }
    impl NativeSessionReader for RetryReader {
        async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
            panic!("receipt verification must not read or wake the session")
        }
        async fn recover_admission(
            &self,
            _: &SessionAddress,
            _: &RequestKey,
        ) -> Result<Option<NativeReceipt>, ReadError> {
            panic!("a durable receipt must not recover or repeat admission")
        }
        async fn reconcile(&self, _: &NativeReceipt) -> Result<Observation, ReadError> {
            panic!("the exact staged recovery reader must be used")
        }
        async fn reconcile_admitted_recovery(
            &self,
            receipt: &NativeReceipt,
            key: &str,
        ) -> Result<Observation, ReadError> {
            assert_eq!(receipt, &self.expected);
            assert_eq!(key, self.key);
            let attempt = self.reads.fetch_add(1, Ordering::SeqCst);
            let mut held = self.held_gate.lock().unwrap();
            // The first native observation succeeds but the commit gate is
            // contended. Release it only on a fresh, exact readback.
            held.take();
            if matches!(self.mode, Readback::BusyOnce) && attempt == 0 {
                let gate = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&self.gate)
                    .unwrap();
                assert_eq!(
                    unsafe { libc::flock(gate.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                    0
                );
                *held = Some(gate);
            }
            Ok(match self.mode {
                Readback::PendingOnce if attempt == 0 => Observation::Pending {
                    receipt: receipt.clone(),
                },
                Readback::AlwaysPending => Observation::Pending {
                    receipt: receipt.clone(),
                },
                Readback::Rejected => Observation::Rejected {
                    receipt: receipt.clone(),
                },
                _ => Observation::Confirmed {
                    receipt: receipt.clone(),
                },
            })
        }
    }

    let suffix = format!("{}:primary", "a".repeat(64));
    let key = format!("codex-recovery:{suffix}");
    let task = format!("codex-recovery-task:{suffix}");
    let intent = format!("codex-recovery-intent:{suffix}");
    let receipt = NativeReceipt {
        target: address(),
        native_id: "exact-recovered-turn".into(),
    };
    for (mode, expected_reads, expected_state) in [
        (Readback::PendingOnce, 2, "confirmed"),
        (Readback::BusyOnce, 2, "confirmed"),
        (Readback::AlwaysPending, 4, "admitted"),
        (Readback::Rejected, 1, "admitted"),
    ] {
        let fixture = Fixture::new("prepared", false);
        let mut db = mutation_connection(&fixture.db);
        db.execute(
            "INSERT INTO tasks(task_id,principal,status,created_at,updated_at)
                    VALUES (?1,'alice','prepared','created','updated')",
            [&task],
        )
        .unwrap();
        db.execute(
            "INSERT INTO intents VALUES (?1,?2,'alice','issued',?3,'payload','admitted',NULL,'created','updated','retain')",
            params![intent, task, key],
        )
        .unwrap();
        let binding = ReceiptBinding {
            intent_id: &intent,
            principal: "alice",
            target_ref: "issued",
            request_key: &key,
            address: &receipt.target,
        };
        herder::application::reconcile::store_native_receipt(
            &mut db, &binding, &receipt, "updated",
        )
        .unwrap();
        db.execute(
            "INSERT INTO humanstop_dispatches VALUES (?1,'scope-1','finished','handoff-time')",
            [&intent],
        )
        .unwrap();
        let row = || {
            db.query_row(
                "SELECT i.state,i.native_receipt,t.status,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.intent_id=?1",
                [&intent],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)),
            )
            .unwrap()
        };
        let before = row();
        let reader = Arc::new(RetryReader {
            key: key.clone(),
            expected: receipt.clone(),
            gate: fixture.gate.clone(),
            mode,
            reads: AtomicUsize::new(0),
            held_gate: Mutex::new(None),
        });
        ScopedReceiptReconciler::new(Arc::new(fixture.authority()), reader.clone()).reconcile(
            identity("alice"),
            grants("alice"),
            task.clone(),
            None,
        );
        let after = row();
        assert_eq!(
            reader.reads.load(Ordering::SeqCst),
            expected_reads,
            "{mode:?}"
        );
        assert_eq!(after.0, expected_state, "{mode:?}");
        assert_eq!(after.1, before.1, "{mode:?}: durable receipt was replaced");
        if expected_state == "confirmed" {
            assert_eq!(after.2, "completed");
            let result: Value = serde_json::from_str(after.3.as_deref().unwrap()).unwrap();
            assert_eq!(
                result["structuredContent"]["native_receipt_id"],
                receipt.native_id
            );
            assert_eq!(result["structuredContent"]["outcome"], "confirmed");
        } else {
            assert_eq!(after, before, "{mode:?}: unsettled task was rewritten");
        }
        let count: u64 = db
            .query_row("SELECT COUNT(*) FROM intents", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2, "{mode:?}: reconciliation created another intent");
    }
}
