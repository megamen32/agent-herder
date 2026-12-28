use super::*;

#[test]
fn an_in_flight_operation_stays_durable() {
    // The dispatched operation stays durable while the native call is in
    // flight; a lost answer therefore never repeats the delivery.
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let (control, ready_rx, go_tx) = Control::blocking("native-0");
    let control = Arc::new(control);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let app = application(&f, &session, control.clone());
    let handle = std::thread::spawn(move || {
        runtime.block_on(app.call(
            &identity(),
            deliver_request(&session, "inflight-key", catalog::DeliveryMode::Start),
        ))
    });
    ready_rx.recv().unwrap();
    let db = Connection::open(&f.db).unwrap();
    let state: String = db
        .query_row(
            "SELECT i.state FROM intents i WHERE i.request_key='inflight-key'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        state, "dispatching",
        "the in-flight operation stays durable"
    );
    drop(db);
    go_tx.send(()).unwrap();
    let value = body(handle.join().unwrap());
    assert!(
        value.get("_herder_delivery_task").is_some(),
        "result: {value}"
    );
}

#[test]
fn a_failed_dispatch_is_never_reported_as_an_unknown_outcome() {
    // A refused native submission is a definite refusal, not an unknown
    // outcome: the caller must be able to act on it.
    struct Refuse;
    impl BoundedNativeHandoff for Refuse {
        fn submit_bounded(
            &self,
            _plan: DispatchPlan,
            _message: &str,
            _key: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            Err(SubmitError::DefinitelyNotSent {
                reason: "fixture refusal".into(),
            })
        }
    }
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let app = ScopedDeliverApplication::new(
        Arc::new(f.authority()),
        instance().clone(),
        grants(&session),
        Arc::new(Reader),
        Arc::new(Refuse),
        "later".into(),
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let value = body(runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "refused-key", catalog::DeliveryMode::Start),
    )));
    // The durable intent is the reconciliation surface: the durable task
    // record carries the concrete refusal, never an unknown outcome.
    assert!(
        value.get("_herder_delivery_task").is_some(),
        "a refused delivery still has a durable task: {value}"
    );
    let db = Connection::open(&f.db).unwrap();
    let (raw, task_status, intent_state): (String, String, String) = db
        .query_row(
            "SELECT t.result_json,t.status,i.state FROM tasks t JOIN intents i ON i.task_id=t.task_id WHERE i.request_key='refused-key'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(result["isError"], true, "refusal: {raw}");
    assert_eq!(result["structuredContent"]["code"], "adapter_refused");
    assert_eq!(result["structuredContent"]["effect"], "none");
    assert_eq!(result["structuredContent"]["retry"], "forbidden");
    assert_eq!(task_status, "completed");
    assert_eq!(intent_state, "rejected");
    assert!(
        !raw.contains("fixture refusal"),
        "private native diagnostic leaked: {raw}"
    );
}

#[test]
fn the_create_outcome_unknown_names_its_recovery_path() {
    // The create diagnostic must tell the caller that the same request key
    // recovers the session instead of creating a second one.
    let diagnostic = serde_json::to_value(herder::error::Diagnostic::create_unknown(Some(
        "mcp-create-intent:abc".into(),
    )))
    .unwrap();
    assert_eq!(diagnostic["effect"], "unknown");
    assert_eq!(diagnostic["retry"], "safe_same_key");
    assert_eq!(diagnostic["receipt_ref"], "mcp-create-intent:abc");
}

#[test]
fn a_repeated_operation_is_recovered_not_resubmitted() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let app = application(&f, &session, control.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let first = body(runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "recovered-key", catalog::DeliveryMode::Start),
    )));
    let second = body(runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "recovered-key", catalog::DeliveryMode::Start),
    )));
    assert_eq!(
        first.get("_herder_delivery_task"),
        second.get("_herder_delivery_task"),
        "repeated key: {first} / {second}"
    );
    assert_ne!(second["code"], "outcome_unknown", "repeated key: {second}");
    assert_eq!(control.calls.load(Ordering::SeqCst), 1);
}
