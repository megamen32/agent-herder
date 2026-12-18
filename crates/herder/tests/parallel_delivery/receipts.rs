use super::*;

#[test]
fn the_receipt_is_readable_and_names_the_effective_delivery_mode() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let app = application(&f, &session, control.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "receipt-key", catalog::DeliveryMode::Start),
    ));
    let receipt = runtime.block_on(app.call(
        &identity(),
        catalog::Request::Deliver(catalog::Deliver::Receipt {
            reconcile: false,
            session_ref: session.clone(),
            request_key: "receipt-key".into(),
        }),
    ));
    let receipt = body(receipt);
    assert_eq!(receipt["found"], true, "receipt: {receipt}");
    assert_eq!(receipt["state"], "admitted", "receipt: {receipt}");
    assert_eq!(
        receipt["effective_delivery_mode"], "start",
        "receipt: {receipt}"
    );
    assert!(
        receipt["native_receipt"]["native_id"].is_string(),
        "receipt: {receipt}"
    );
}

/// A fresh authority handle over the same store proves the receipt is durable.
#[test]
fn the_receipt_survives_a_restart() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    {
        let app = application(&f, &session, control.clone());
        runtime.block_on(app.call(
            &identity(),
            deliver_request(&session, "restart-key", catalog::DeliveryMode::Start),
        ));
    }
    // A new application instance stands in for a restarted process.
    let restarted = ScopedDeliverApplication::new(
        Arc::new(f.authority()),
        instance().clone(),
        grants(&session),
        Arc::new(Reader),
        Arc::new(Control::new(None)),
        "later".into(),
    )
    .unwrap();
    let receipt = runtime.block_on(restarted.call(
        &identity(),
        catalog::Request::Deliver(catalog::Deliver::Receipt {
            reconcile: false,
            session_ref: session.clone(),
            request_key: "restart-key".into(),
        }),
    ));
    let receipt = body(receipt);
    assert_eq!(receipt["found"], true, "receipt after restart: {receipt}");
    assert_eq!(
        receipt["state"], "admitted",
        "receipt after restart: {receipt}"
    );
    assert_eq!(control.calls.load(Ordering::SeqCst), 1);
}

/// The adapter's capabilities decide the mode; the caller does not guess.
#[test]
fn the_delivery_mode_is_negotiated_from_the_adapter() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let app = application(&f, &session, control.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "queue-key", catalog::DeliveryMode::Queue),
    ));
    let seen = control.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "one native submission: {seen:?}");
    assert!(
        matches!(seen[0].1, SendMode::Start | SendMode::Queue),
        "the negotiated mode must be one the adapter supports: {seen:?}"
    );
    let receipt = runtime.block_on(app.call(
        &identity(),
        catalog::Request::Deliver(catalog::Deliver::Receipt {
            reconcile: false,
            session_ref: session.clone(),
            request_key: "queue-key".into(),
        }),
    ));
    let receipt = body(receipt);
    assert_eq!(receipt["found"], true, "receipt: {receipt}");
    assert!(
        receipt["effective_delivery_mode"].is_string(),
        "the receipt must name the effective mode: {receipt}"
    );
}
