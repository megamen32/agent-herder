use super::*;
use crate::domain::adapter::{ReadError, SessionSnapshot};
use crate::domain::address::{InstanceRef, NodeRef, SessionAddress};
use crate::mcp::catalog::DeliveryPeer;
use std::cell::Cell;

// The three dispatch/restart cases now run under scoped authority in
// tests/scoped_stop_gate.rs, retaining their original names and checks.

#[test]
fn missing_receipt_recovery_decision_table() {
    use MissingReceiptDecision::*;

    let cases = [
        (None, NotFound),
        (
            Some(IntentRecoveryState::new("dispatching", false)),
            MarkUnknown,
        ),
        (
            Some(IntentRecoveryState::new("admitted", false)),
            MarkUnknown,
        ),
        (Some(IntentRecoveryState::new("unknown", false)), Unknown),
        (
            Some(IntentRecoveryState::new("dispatching", true)),
            ReceiptNeedsDecoding,
        ),
        (
            Some(IntentRecoveryState::new("admitted", true)),
            ReceiptNeedsDecoding,
        ),
        (
            Some(IntentRecoveryState::new("unknown", true)),
            ReceiptNeedsDecoding,
        ),
        (
            Some(IntentRecoveryState::new("confirmed", false)),
            NotRecoverable,
        ),
        (
            Some(IntentRecoveryState::new("rejected", false)),
            NotRecoverable,
        ),
        (
            Some(IntentRecoveryState::new("prepared", false)),
            NotRecoverable,
        ),
    ];

    for (state, expected) in cases {
        assert_eq!(missing_receipt_recovery_decision(state), expected);
    }
}

#[test]
fn sha256_matches_standard_vectors() {
    fn hex(data: &[u8]) -> String {
        sha256(data).iter().map(|b| format!("{b:02x}")).collect()
    }
    assert_eq!(
        hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(&vec![b'a'; 1_000_000]),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}

#[tokio::test]
async fn stored_receipt_is_bound_to_intent_address_and_corruption_is_unknown() {
    use rusqlite::functions::FunctionFlags;
    let mut c = Connection::open_in_memory().unwrap();
    c.create_scalar_function(
        "herder_writer_version",
        0,
        FunctionFlags::SQLITE_UTF8,
        |_| Ok(1),
    )
    .unwrap();
    c.execute_batch(include_str!("../store/schema.sql"))
        .unwrap();
    c.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES ('t','p','prepared','a','a')", []).unwrap();
    c.execute("INSERT INTO intents(intent_id,task_id,principal,target,request_key,payload_hash,state,created_at,updated_at,retain_until) VALUES ('i','t','p','target','key','hash','dispatching','a','a','later')", []).unwrap();
    let r = receipt();
    let sender = DeliveryPeer {
        host_id: "server-44".into(),
        harness: "codex".into(),
        native_session_id: "sender-session".into(),
    };
    let binding = ReceiptBinding {
        intent_id: "i",
        principal: "p",
        target_ref: "target",
        request_key: "key",
        address: &r.target,
    };
    assert_eq!(
        store_native_receipt_with_sender(&mut c, &binding, &r, "now", Some(&sender)).unwrap(),
        StoreReceipt::Stored
    );
    assert_eq!(
        store_native_receipt_with_sender(&mut c, &binding, &r, "later", Some(&sender)).unwrap(),
        StoreReceipt::AlreadyStored
    );
    assert_eq!(
        load_native_receipt(&c, &binding).unwrap(),
        StoredReceipt::Found(r.clone())
    );
    assert_eq!(
        load_receipt_sender(&c, &binding).unwrap(),
        Some(sender.clone())
    );
    let mut foreign = r.clone();
    foreign.target.instance.node.0 = "other".into();
    let wrong = ReceiptBinding {
        address: &foreign.target,
        ..binding
    };
    assert_eq!(
        load_native_receipt(&c, &wrong).unwrap(),
        StoredReceipt::Unknown
    );
    assert_eq!(
        store_native_receipt(&mut c, &binding, &foreign, "later").unwrap(),
        StoreReceipt::Mismatch
    );
    let reader = Fake {
        calls: Cell::new(0),
        result: Ok(Observation::Confirmed { receipt: r.clone() }),
    };
    assert_eq!(
        reconcile_stored_receipt(&c, &wrong, &reader).await.unwrap(),
        Reconciliation::Unknown
    );
    assert_eq!(reader.calls.get(), 0);
    let wrong_key = ReceiptBinding {
        request_key: "another",
        ..binding
    };
    assert_eq!(
        load_native_receipt(&c, &wrong_key).unwrap(),
        StoredReceipt::Unknown
    );
    let encoded: String = c
        .query_row(
            "SELECT native_receipt FROM intents WHERE intent_id='i'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let mut future: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    future["version"] = 2.into();
    c.execute(
        "UPDATE intents SET native_receipt=?1 WHERE intent_id='i'",
        [future.to_string()],
    )
    .unwrap();
    assert_eq!(
        reconcile_stored_receipt(&c, &binding, &reader)
            .await
            .unwrap(),
        Reconciliation::Unknown
    );
    assert_eq!(reader.calls.get(), 0);
    c.execute(
        "UPDATE intents SET native_receipt = '{bad' WHERE intent_id='i'",
        [],
    )
    .unwrap();
    assert_eq!(
        reconcile_stored_receipt(&c, &binding, &reader)
            .await
            .unwrap(),
        Reconciliation::Unknown
    );
    assert_eq!(reader.calls.get(), 0);
    assert_eq!(
        store_native_receipt(&mut c, &binding, &r, "later").unwrap(),
        StoreReceipt::Mismatch
    );
    let persisted: String = c
        .query_row(
            "SELECT native_receipt FROM intents WHERE intent_id='i'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(persisted, "{bad");
}

#[test]
fn attachments_binding_preserves_text_keys_and_cannot_be_forged_by_prompt_text() {
    use crate::domain::{
        adapter::{DispatchPlan, SendMode},
        attachment::InlineAttachment,
    };
    let plan = DispatchPlan {
        target: receipt().target,
        mode: SendMode::Start,
        expected_turn: None,
    };
    let instance = &plan.target.instance;
    let text = "Привет \"QA\"\nline\\path";
    let plain = SendPayload::new(text, &[]).unwrap();
    assert_eq!(
        create_payload_binding(instance, plain),
        "create-v1:8be53d21a4b814b127248682413f0f98865d19863a8d82fdac9f07e7ab7627e5"
    );

    let files = [InlineAttachment {
        name: "file".into(),
        mime_type: "text/plain".into(),
        data_base64: "YQ==".into(),
    }];
    let upload = SendPayload::new(text, &files).unwrap();
    let forged = serde_json::to_string(&upload.binding()).unwrap();
    for other in [plain, forged.as_str().into()] {
        assert_ne!(
            create_payload_binding(instance, other),
            create_payload_binding(instance, upload)
        );
        assert_ne!(
            dispatch_payload_binding(&plan, other),
            dispatch_payload_binding(&plan, upload)
        );
    }
}

#[test]
fn sender_is_durable_attribution_but_not_effect_identity_or_caller_authority() {
    use crate::domain::adapter::{DispatchPlan, SendMode};
    let plan = DispatchPlan {
        target: receipt().target,
        mode: SendMode::Start,
        expected_turn: None,
    };
    let first = DeliveryPeer {
        host_id: "server-44".into(),
        harness: "codex".into(),
        native_session_id: "sender-a".into(),
    };
    let second = DeliveryPeer {
        native_session_id: "sender-b".into(),
        ..first.clone()
    };
    assert_eq!(
        dispatch_payload_binding_with_sender(&plan, "message", Some(&first)),
        dispatch_payload_binding_with_sender(&plan, "message", Some(&second))
    );
    assert_eq!(
        dispatch_payload_binding(&plan, "message"),
        dispatch_payload_binding_with_sender(&plan, "message", None)
    );
}

fn receipt() -> NativeReceipt {
    NativeReceipt {
        target: SessionAddress {
            instance: InstanceRef {
                node: NodeRef("node".into()),
                instance_id: "instance".into(),
            },
            native_session_id: "session".into(),
        },
        native_id: "admission".into(),
    }
}
struct Fake {
    calls: Cell<usize>,
    result: Result<Observation, ReadError>,
}
impl NativeSessionReader for Fake {
    async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        panic!("snapshot is not receipt readback")
    }
    async fn reconcile(&self, _: &NativeReceipt) -> Result<Observation, ReadError> {
        self.calls.set(self.calls.get() + 1);
        self.result.clone()
    }
}
#[tokio::test]
async fn missing_unknown_and_exact_confirmed_are_distinct_and_never_send() {
    let r = receipt();
    let f = Fake {
        calls: Cell::new(0),
        result: Ok(Observation::Confirmed { receipt: r.clone() }),
    };
    assert_eq!(
        reconcile_dispatching(&f, None).await,
        Reconciliation::ReceiptAbsent
    );
    assert_eq!(f.calls.get(), 0);
    assert_eq!(
        reconcile_dispatching(&f, Some(&r)).await,
        Reconciliation::Confirmed(r.clone())
    );
    let f = Fake {
        calls: Cell::new(0),
        result: Err(ReadError("offline".into())),
    };
    assert_eq!(
        reconcile_dispatching(&f, Some(&r)).await,
        Reconciliation::Unknown
    );
    let f = Fake {
        calls: Cell::new(0),
        result: Ok(Observation::Unknown { receipt: r.clone() }),
    };
    assert_eq!(
        reconcile_dispatching(&f, Some(&r)).await,
        Reconciliation::Unknown
    );
    let mut other = r.clone();
    other.target.instance.node.0 = "other-node".into();
    let f = Fake {
        calls: Cell::new(0),
        result: Ok(Observation::Confirmed { receipt: other }),
    };
    assert_eq!(
        reconcile_dispatching(&f, Some(&r)).await,
        Reconciliation::Unknown
    );
    let mut other = r.clone();
    other.native_id = "different".into();
    let f = Fake {
        calls: Cell::new(0),
        result: Ok(Observation::Confirmed { receipt: other }),
    };
    assert_eq!(
        reconcile_dispatching(&f, Some(&r)).await,
        Reconciliation::Unknown
    );
    let f = Fake {
        calls: Cell::new(0),
        result: Ok(Observation::Pending { receipt: r.clone() }),
    };
    assert_eq!(
        reconcile_dispatching(&f, Some(&r)).await,
        Reconciliation::Pending(r.clone())
    );
    let f = Fake {
        calls: Cell::new(0),
        result: Ok(Observation::Rejected { receipt: r.clone() }),
    };
    assert_eq!(
        reconcile_dispatching(&f, Some(&r)).await,
        Reconciliation::Rejected(r.clone())
    );
    let mut invalid = r.clone();
    invalid.native_id.clear();
    let f = Fake {
        calls: Cell::new(0),
        result: Ok(Observation::Confirmed {
            receipt: invalid.clone(),
        }),
    };
    assert_eq!(
        reconcile_dispatching(&f, Some(&invalid)).await,
        Reconciliation::Unknown
    );
    assert_eq!(f.calls.get(), 0);
}

#[test]
fn restart_persists_unknown_without_receipt_and_never_reclaims_dispatch() {
    use rusqlite::{Connection, functions::FunctionFlags};
    let path = std::env::temp_dir().join(format!(
        "herder-reconcile-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());
    let open = || {
        let c = Connection::open(&path).unwrap();
        c.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            |_| Ok(1),
        )
        .unwrap();
        c
    };
    let mut c = open();
    c.execute_batch(include_str!("../store/schema.sql"))
        .unwrap();
    c.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES ('t','p','prepared','a','a')", []).unwrap();
    c.execute("INSERT INTO intents(intent_id,task_id,principal,target,request_key,payload_hash,state,created_at,updated_at,retain_until) VALUES ('i','t','p','target','key','hash','dispatching','a','a','later')", []).unwrap();
    drop(c);
    c = open();
    let r = receipt();
    let binding = ReceiptBinding {
        intent_id: "i",
        principal: "p",
        target_ref: "target",
        request_key: "key",
        address: &r.target,
    };
    assert_eq!(
        store_native_receipt(&mut c, &binding, &r, "restart").unwrap(),
        StoreReceipt::Stored
    );
    drop(c);
    c = open();
    assert_eq!(
        load_native_receipt(&c, &binding).unwrap(),
        StoredReceipt::Found(r.clone())
    );
    c.execute(
        "UPDATE intents SET native_receipt=NULL WHERE intent_id='i'",
        [],
    )
    .unwrap();
    assert_eq!(
        recover_missing_receipt(&mut c, "i", "restart").unwrap(),
        MissingReceiptRecovery::Unknown
    );
    drop(c);
    c = open();
    let state: (String, String, String) = c
        .query_row(
            "SELECT state, request_key, updated_at FROM intents WHERE intent_id='i'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(state, ("unknown".into(), "key".into(), "restart".into()));
    assert_eq!(
        c.execute(
            "UPDATE intents SET state='dispatching' WHERE intent_id='i' AND state='prepared'",
            []
        )
        .unwrap(),
        0
    );
    assert_eq!(
        recover_missing_receipt(&mut c, "i", "again").unwrap(),
        MissingReceiptRecovery::Unknown
    );
    assert_eq!(
        recover_missing_receipt(&mut c, "missing", "again").unwrap(),
        MissingReceiptRecovery::NotFound
    );
    c.execute(
        "UPDATE intents SET state='admitted', native_receipt='opaque' WHERE intent_id='i'",
        [],
    )
    .unwrap();
    assert_eq!(
        recover_missing_receipt(&mut c, "i", "again").unwrap(),
        MissingReceiptRecovery::ReceiptNeedsDecoding
    );
    let state: String = c
        .query_row("SELECT state FROM intents WHERE intent_id='i'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(state, "admitted");
    c.execute(
        "UPDATE intents SET state='confirmed', native_receipt=NULL WHERE intent_id='i'",
        [],
    )
    .unwrap();
    assert_eq!(
        recover_missing_receipt(&mut c, "i", "again").unwrap(),
        MissingReceiptRecovery::NotRecoverable
    );
    c.execute(
        "UPDATE intents SET state='dispatching' WHERE intent_id='i'",
        [],
    )
    .unwrap();
    c.pragma_update(None, "user_version", 2).unwrap();
    assert!(recover_missing_receipt(&mut c, "i", "again").is_err());
    let state: String = c
        .query_row("SELECT state FROM intents WHERE intent_id='i'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(state, "dispatching");
}
