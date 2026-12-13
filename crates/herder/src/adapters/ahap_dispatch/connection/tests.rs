use super::*;

#[test]
fn broken_output_after_create_stops_before_second_effect() {
    let profile = Profile::new("opencode", &["createSession"]).unwrap();
    let create = || {
        request(
            "createSession",
            json!({"options":{"cwd":"/project","name":"x"}}),
        )
    };
    let mut handshake = vec![];
    stdio::serve_stream(
        &profile,
        Delivery::Push,
        [Ok(hello())],
        &mut handshake,
        |_| unreachable!(),
    )
    .unwrap();
    // A fixed-size writer accepts the handshake, then loses the receipt.
    let mut calls = 0;
    let result = stdio::serve_stream(
        &profile,
        Delivery::Push,
        [hello(), create(), create()].map(Ok),
        handshake.as_mut_slice(),
        |call| {
            assert_eq!(call.method(), "createSession");
            calls += 1;
            Observation::Reply(Ok(json!({"id":"created"})))
        },
    );
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::WriteZero);
    assert_eq!(calls, 1);
}

fn request(method: &str, params: Value) -> Input {
    Input::Request(
        json!({"jsonrpc":"2.0","method":method,"id":method,"params":params})
            .to_string()
            .into_bytes(),
    )
}

fn hello() -> Input {
    request(
        "initialize",
        json!({"harness":"opencode","ahapVersion":"0.1"}),
    )
}

#[test]
fn connection_barrier_failed_subscription_and_reconnect() {
    let p = Profile::new("opencode", &["init", "subscribeEvents", "pollEvents"]).unwrap();
    for success in [false, true] {
        let mut c = Connection::new(Delivery::Poll);
        let sub = || request("subscribeEvents", json!({}));
        assert!(matches!(c.step(&p,hello()),Step::Emit(v) if v["result"]["harness"]=="opencode"));
        assert!(matches!(c.step(&p,sub()),Step::Emit(v) if v["error"]["code"]==-32600));
        let Step::Invoke(id, call) = c.step(&p, request("init", json!({}))) else {
            panic!()
        };
        c.complete(&p, id, call, Observation::Reply(Ok(Value::Null)));
        let Step::Invoke(id, call) = c.step(&p, sub()) else {
            panic!()
        };
        let result = if success {
            Ok(Value::Null)
        } else {
            Err(BAD_RESULT)
        };
        c.complete(&p, id, call, Observation::Reply(result));
        assert_eq!(matches!(c.step(&p, sub()), Step::Invoke(..)), !success);
        c.step(&p, Input::Event(event("session.created")));
        assert_eq!(c.events.queue.len(), usize::from(success));
        c.step(&p, request("shutdown", json!({})));
        assert!(c.closed());
        assert!(matches!(c.step(&p, hello()), Step::Ignore));
    }
}

#[test]
fn one_listener_no_duplicate_delivery_on_wire() {
    let p = Profile::new("opencode", &["subscribeEvents", "pollEvents"]).unwrap();
    for mode in [Delivery::Push, Delivery::Poll] {
        let mut foreign = event("turn.failed");
        foreign.harness = "other".into();
        let inputs = [
            hello(),
            request("subscribeEvents", json!({})),
            Input::Event(event("turn.started")),
            request("subscribeEvents", json!({})),
            Input::Event(foreign),
            request("pollEvents", json!({})),
            request("pollEvents", json!({})),
        ];
        let mut calls = 0;
        let mut out = vec![];
        stdio::serve_stream(&p, mode, inputs.map(Ok), &mut out, |call| {
            assert_eq!(call.method(), "subscribeEvents");
            calls += 1;
            Observation::Reply(Ok(Value::Null))
        })
        .unwrap();
        assert_eq!(calls, 1);
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.matches("turn.started").count(), 1);
        assert!(!text.contains("turn.failed"));
        assert_eq!(
            text.lines().count(),
            if mode == Delivery::Push { 6 } else { 5 }
        );
    }
}

// ahap-opencode-runner: lost Start; external-registry: reader dies after initialize.
#[test]
fn provider_death_never_replays_or_falls_back() {
    let p = Profile::new("opencode", &["sendMessage", "getSession"]).unwrap();
    for method in ["sendMessage", "getSession"] {
        let mut params = json!({"id":"native"});
        if method == "sendMessage" {
            params["options"] = json!({"message":"start","inputId":"original","steer":true});
        }
        let inputs = [
            hello(),
            request(method, params.clone()),
            request(method, params.clone()),
        ];
        let mut calls = 0;
        let mut out = vec![];
        stdio::serve_stream(&p, Delivery::Push, inputs.map(Ok), &mut out, |call| {
            assert_eq!(call.params.id.as_deref(), Some("native"));
            assert_eq!(call.params.options.as_ref(), params.get("options"));
            calls += 1;
            Observation::Disconnected
        })
        .unwrap();
        assert_eq!(calls, 1);
        let frames: Vec<Value> = serde_json::Deserializer::from_slice(&out)
            .into_iter()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(frames.len(), 2);
        let error = &frames[1]["error"];
        assert_eq!(error["code"], -32000);
        if method == "sendMessage" {
            assert_eq!(
                error["data"],
                json!({"outcome":"unknown","retryable":false})
            );
        } else {
            assert!(error.get("data").is_none());
        }
    }
}

fn event(kind: &str) -> HarnessEvent {
    serde_json::from_value(json!({"kind":kind,"harness":"opencode"})).unwrap()
}

#[test]
fn delivery_and_order() {
    assert_eq!(Delivery::from_setting(None), Delivery::Push);
    assert_eq!(Delivery::from_setting(Some("poll")), Delivery::Poll);
    let kinds = [
        "session.created",
        "session.updated",
        "session.deleted",
        "turn.started",
        "turn.completed",
        "turn.failed",
        "message.updated",
        "permission.requested",
        "permission.resolved",
        "model.changed",
        "process.connected",
        "process.disconnected",
    ];
    for mode in [Delivery::Push, Delivery::Poll] {
        let mut events = Events::new(mode);
        assert!(events.accept(event(kinds[0])).is_none());
        assert!(events.drain().is_err());
        events.subscribed = true;
        for kind in kinds {
            let push = events.accept(event(kind));
            assert_eq!(
                push,
                (mode == Delivery::Push)
                    .then(|| json!({"jsonrpc":"2.0","method":"event","params":event(kind)}))
            );
        }
        let batch = events.drain().unwrap();
        let expected = if mode == Delivery::Poll {
            kinds.map(event).to_vec()
        } else {
            vec![]
        };
        assert_eq!(batch, json!({"events":expected,"dropped":0}));
    }
}

#[test]
fn overflow_keeps_newest_and_resets_losses() {
    let mut events = Events::new(Delivery::Poll);
    events.subscribed = true;
    let mut oversized = event("session.updated");
    oversized.session_id = Some("x".repeat(stdio::MAX as usize / 2));
    events.accept(oversized);
    assert_eq!(events.drain().unwrap(), json!({"events":[],"dropped":1}));
    for i in 0..LIMIT + 2 {
        let mut e = event("message.updated");
        e.message_id = Some(i.to_string());
        events.accept(e);
    }
    let batch = events.drain().unwrap();
    assert_eq!(batch["events"][0]["messageId"], "2");
    assert_eq!(batch["dropped"], 2);
    assert_eq!(events.drain().unwrap(), json!({"events":[],"dropped":0}));
}
