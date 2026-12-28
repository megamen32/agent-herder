use super::*;

pub(super) struct ReceiptReadOnlyNative;
impl NativeSessionReader for ReceiptReadOnlyNative {
    async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        panic!("receipt lookup must not call the native reader")
    }
    async fn reconcile(&self, _: &NativeReceipt) -> Result<Observation, ReadError> {
        panic!("receipt lookup must not reconcile native state")
    }
}
impl BoundedNativeHandoff for ReceiptReadOnlyNative {
    fn submit_bounded(
        &self,
        _: DispatchPlan,
        _: &str,
        _: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        panic!("receipt lookup must not submit")
    }
}
pub(super) fn canonical_receipt_fixture(confirmed: bool) -> (Fixture, String, String) {
    let fixture = Fixture::new("unknown", true);
    let suffix = Sha256::digest(
        serde_json::to_vec(&("mcp-deliver-v1", "alice", "issued", "original-key")).unwrap(),
    )
    .iter()
    .map(|byte| format!("{byte:02x}"))
    .collect::<String>();
    let task = format!("mcp-delivery-task:{suffix}");
    let intent = format!("mcp-delivery-intent:{suffix}");
    let mut connection = mutation_connection(&fixture.db);
    connection
        .pragma_update(None, "defer_foreign_keys", true)
        .unwrap();
    let tx = connection.transaction().unwrap();
    tx.execute("UPDATE tasks SET task_id=?1 WHERE task_id='task'", [&task])
        .unwrap();
    tx.execute(
        "UPDATE intents SET intent_id=?1,task_id=?2 WHERE intent_id='intent'",
        params![intent, task],
    )
    .unwrap();
    if confirmed {
        let address = address();
        let binding = ReceiptBinding {
            intent_id: &intent,
            principal: "alice",
            target_ref: "issued",
            request_key: "original-key",
            address: &address,
        };
        let receipt = NativeReceipt {
            target: address.clone(),
            native_id: "native-message-exact".into(),
        };
        let encoded =
            json!({"version":1,"intent_id":binding.intent_id,"principal":binding.principal,
            "target_ref":binding.target_ref,"request_key":binding.request_key,
            "address":binding.address,"native_id":receipt.native_id})
            .to_string();
        tx.execute(
            "UPDATE intents SET state='confirmed',native_receipt=?1 WHERE intent_id=?2",
            params![encoded, intent],
        )
        .unwrap();
        tx.execute("UPDATE tasks SET result_json=?1 WHERE task_id=?2",
            params![json!({"content":[],"structuredContent":{"outcome":"confirmed","native_receipt_id":"native-message-exact"}}).to_string(),task]).unwrap();
    }
    tx.commit().unwrap();
    (fixture, task, intent)
}
pub(super) fn receipt_read_app(
    fixture: &Fixture,
    allowed: Vec<Grant>,
) -> herder::application::scoped_stop::mcp_deliver::ScopedDeliverApplication<
    ReceiptReadOnlyNative,
    ReceiptReadOnlyNative,
> {
    herder::application::scoped_stop::mcp_deliver::ScopedDeliverApplication::new(
        Arc::new(fixture.authority()),
        address().instance,
        allowed,
        Arc::new(ReceiptReadOnlyNative),
        Arc::new(ReceiptReadOnlyNative),
        "retain".into(),
    )
    .unwrap()
}
pub(super) fn receipt_read_request(key: &str) -> herder::mcp::catalog::Request {
    herder::mcp::catalog::Request::Deliver(herder::mcp::catalog::Deliver::Receipt {
        reconcile: false,
        session_ref: "issued".into(),
        request_key: key.into(),
    })
}
#[tokio::test]
async fn canonical_delivery_receipt_read_preserves_unknown_under_human_stop_without_native_io() {
    use herder::mcp::transport::ApplicationPort;
    let (fixture, task, _) = canonical_receipt_fixture(false);
    fixture
        .execute("INSERT INTO humanstop_holds VALUES ('global','human instruction','held',NULL)");
    let before: (String,Option<String>,String) = Connection::open(&fixture.db).unwrap().query_row(
        "SELECT i.state,i.native_receipt,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE t.task_id=?1",
        [&task],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
    let app = receipt_read_app(&fixture, grants("alice"));
    let result = app
        .call(&identity("alice"), receipt_read_request("original-key"))
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true));
    let value = result.structured_content.unwrap();
    assert_eq!(value["found"], true);
    assert_eq!(value["state"], "unknown");
    assert_eq!(value["task_ref"], task);
    assert!(value["native_receipt"].is_null());
    let after: (String,Option<String>,String) = Connection::open(&fixture.db).unwrap().query_row(
        "SELECT i.state,i.native_receipt,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE t.task_id=?1",
        [&task],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
    assert_eq!(before, after);
    let held:bool=Connection::open(&fixture.db).unwrap().query_row(
        "SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref='global' AND released_at IS NULL)",[],|row|row.get(0)).unwrap();
    assert!(held);
}
#[tokio::test]
async fn canonical_delivery_receipt_read_is_scoped_and_rejects_unbound_confirmation() {
    use herder::mcp::transport::ApplicationPort;
    let (fixture, _, intent) = canonical_receipt_fixture(true);
    let app = receipt_read_app(&fixture, grants("alice"));
    let result = app
        .call(&identity("alice"), receipt_read_request("original-key"))
        .await
        .unwrap();
    let value = result.structured_content.unwrap();
    assert_eq!(value["state"], "confirmed");
    assert_eq!(value["native_receipt"]["native_id"], "native-message-exact");
    assert_eq!(value["target"]["native_session_id"], "native-session");
    assert_eq!(value["delivery_mode"], "start");
    let missing = app
        .call(&identity("alice"), receipt_read_request("different-key"))
        .await
        .unwrap();
    assert_eq!(missing.structured_content.unwrap()["found"], false);
    let denied = app
        .call(&identity("bob"), receipt_read_request("original-key"))
        .await
        .unwrap();
    assert_eq!(denied.is_error, Some(true));
    let other = receipt_read_app(&fixture, grants("bob"));
    let unrelated = other
        .call(&identity("bob"), receipt_read_request("original-key"))
        .await
        .unwrap();
    assert_eq!(unrelated.structured_content.unwrap()["found"], false);
    mutation_connection(&fixture.db)
        .execute(
            "UPDATE intents SET native_receipt='{}' WHERE intent_id=?1",
            [&intent],
        )
        .unwrap();
    let corrupt = app
        .call(&identity("alice"), receipt_read_request("original-key"))
        .await
        .unwrap();
    assert_eq!(corrupt.is_error, Some(true));
    assert_eq!(
        corrupt.structured_content.unwrap()["code"],
        "delivery_receipt_unavailable"
    );
}

#[test]
fn canonical_resume_payload_matches_typescript_golden_vector() {
    let plan = herder::domain::adapter::DispatchPlan {
        target: SessionAddress {
            instance: InstanceRef {
                node: NodeRef("qa-node".into()),
                instance_id: "qa-instance".into(),
            },
            native_session_id: "thread-qa".into(),
        },
        mode: herder::domain::adapter::SendMode::Start,
        expected_turn: None,
    };
    assert_eq!(
        herder::application::reconcile::dispatch_payload_binding(
            &plan,
            "Привет \"QA\"\nline\\path"
        ),
        "sha256-dispatch-v1:e894ba7ab624401b386b68164016c11265b68e7493ccfc4c9e60096bcc364589"
    );
}
