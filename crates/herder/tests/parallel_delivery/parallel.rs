use super::*;

#[test]
fn ten_parallel_sessions_are_all_admitted() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 10);
    let control = Arc::new(Control::new(None));
    let mut handles = Vec::new();
    for (index, session) in sessions.iter().enumerate() {
        let session = session.clone();
        let key = format!("parallel-key-{index}");
        let app = application(&f, &session, control.clone());
        handles.push(std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(app.call(
                &identity(),
                deliver_request(&session, &key, catalog::DeliveryMode::Start),
            ))
        }));
    }
    let mut admitted = 0;
    for handle in handles {
        let value = body(handle.join().unwrap());
        assert!(
            value.get("_herder_delivery_task").is_some(),
            "delivery result: {value}"
        );
        admitted += 1;
    }
    assert_eq!(admitted, 10);
    assert_eq!(control.calls.load(Ordering::SeqCst), 10);
}

#[test]
fn a_hung_adapter_does_not_block_the_other_sessions() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 2);
    let (control, ready_rx, go_tx) = Control::blocking("native-0");
    let control = Arc::new(control);
    let hung_session = sessions[0].clone();
    let other_session = sessions[1].clone();
    let hung = {
        let control = control.clone();
        let session = hung_session.clone();
        let f = f.clone();
        let app = application(&f, &session, control);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(app.call(
                &identity(),
                deliver_request(&session, "hung-key", catalog::DeliveryMode::Start),
            ))
        })
    };
    ready_rx.recv().unwrap();
    // The second session is admitted while the first one is inside its
    // bounded native handoff.
    let other = {
        let control = control.clone();
        let session = other_session.clone();
        let f = f.clone();
        let app = application(&f, &session, control);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(app.call(
                &identity(),
                deliver_request(&session, "other-key", catalog::DeliveryMode::Start),
            ))
        })
    };
    let value = body(other.join().unwrap());
    assert!(
        value.get("_herder_delivery_task").is_some(),
        "the second session must not wait for the hung adapter: {value}"
    );
    go_tx.send(()).unwrap();
    let value = body(hung.join().unwrap());
    assert!(
        value.get("_herder_delivery_task").is_some(),
        "the hung session must finish: {value}"
    );
    assert_eq!(control.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn the_same_request_key_delivers_only_once() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let app = application(&f, &session, control.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let first = runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "same-key", catalog::DeliveryMode::Start),
    ));
    let second = runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "same-key", catalog::DeliveryMode::Start),
    ));
    let first = body(first);
    let second = body(second);
    assert_eq!(
        first.get("_herder_delivery_task"),
        second.get("_herder_delivery_task"),
        "the same request key must return the same operation: {first} / {second}"
    );
    assert_eq!(control.calls.load(Ordering::SeqCst), 1);
}
