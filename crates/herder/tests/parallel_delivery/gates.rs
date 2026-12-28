use super::*;

/// A busy gate is an honest, retryable refusal - never an unknown outcome.
#[test]
fn a_busy_gate_is_reported_as_scope_busy() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let app = application(&f, &session, control.clone());
    // Hold the canonical gate exactly like an in-flight native handoff.
    let meta = fs::metadata(&f.gate).unwrap();
    let guard = acquire_pinned(&f.gate, meta.dev(), meta.ino()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "busy-key", catalog::DeliveryMode::Start),
    ));
    let value = body(result);
    assert_eq!(
        value["code"], "scope_busy",
        "a busy gate must not be reported as an unknown outcome: {value}"
    );
    assert_eq!(value["effect"], "none", "busy diagnostic: {value}");
    assert_eq!(value["retry"], "safe_same_key", "busy diagnostic: {value}");
    assert_eq!(control.calls.load(Ordering::SeqCst), 0);
    drop(guard);
}

/// Reads never take the exclusive write gate, so one busy adapter cannot make
/// an unrelated session unreadable.
#[test]
fn reads_stay_available_while_the_gate_is_held() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let meta = fs::metadata(&f.gate).unwrap();
    let guard = acquire_pinned(&f.gate, meta.dev(), meta.ino()).unwrap();
    let authority = f.authority();
    let read = authority.resolve_session_read(
        &identity(),
        &grants(&session),
        &SessionRef(session.clone()),
        instance(),
    );
    assert!(
        read.is_ok(),
        "a read must not need the write gate: {read:?}"
    );
    drop(guard);
}

#[test]
fn the_delivery_is_admitted_as_a_durable_dispatch() {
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
        deliver_request(&session, "durable-key", catalog::DeliveryMode::Start),
    ));
    let db = Connection::open(&f.db).unwrap();
    let (state, phase): (String, String) = db
        .query_row(
            "SELECT i.state, d.phase FROM intents i JOIN humanstop_dispatches d ON d.intent_id=i.intent_id WHERE i.request_key='durable-key'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "admitted");
    assert_eq!(phase, "finished");
    drop(db);
}
