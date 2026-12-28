use super::*;
use serde_json::json;

fn row(v: Value) -> serde_json::Map<String, Value> {
    v.as_object().cloned().expect("object fixture")
}

/// Preflight as proven before the boundary: model `p/m`, build permission.
fn before() -> Preflight {
    Preflight {
        session_id: "s1".into(),
        workspace_path: "/repo".into(),
        fingerprint: "f".into(),
        model_selection: row(json!({"providerId":"p","modelId":"m"})),
        permission: row(json!({"mode":"build"})),
        last_turn_id: Some("t1".into()),
        message_count: 1,
    }
}

fn request() -> Request<'static> {
    Request {
        queue: true,
        steer: false,
        input_id: Some("input-1"),
        durable_delivery: false,
        recovery_boundary: false,
    }
}

/// Live `readSession` payload of an idle, unoccupied runtime with the preflight settings.
fn idle_payload() -> Value {
    json!({
        "session": {"sessionId":"s1","status":"idle"},
        "runtime": {"activeTurnId":null,"activeTurnKind":null,"pendingRequestIds":[]},
        "settings": {"model":{"current":{"providerId":"p","modelId":"m"}},
            "permission":{"mode":"build","rulesRevision":2}},
    })
}

/// Full V4 queue snapshot of a draft session with an empty, settled queue.
fn settled_queue() -> Value {
    json!({
        "sessionId": "s1", "revision": 4,
        "queue": {"items": [], "autoDrain": false},
        "control": {"phase":"draft","sessionEnded":false,"activeWorks":[],"apiRetry":null,
            "stopState":"idle","canStop":false},
    })
}

#[test]
fn admit_table_refuses_every_unsupported_or_unsafe_request_shape() {
    let cases: Vec<(bool, Request, bool)> = vec![
        (true, request(), true),
        (false, request(), false),
        (
            true,
            Request {
                queue: false,
                ..request()
            },
            false,
        ),
        (
            true,
            Request {
                steer: true,
                ..request()
            },
            false,
        ),
        (
            true,
            Request {
                input_id: None,
                ..request()
            },
            false,
        ),
        (
            true,
            Request {
                input_id: Some("   "),
                ..request()
            },
            false,
        ),
        (
            true,
            Request {
                input_id: Some("a\u{7}b"),
                ..request()
            },
            false,
        ),
        (
            true,
            Request {
                input_id: Some("a\u{7f}"),
                ..request()
            },
            false,
        ),
        (
            true,
            Request {
                durable_delivery: true,
                ..request()
            },
            false,
        ),
        (
            true,
            Request {
                recovery_boundary: true,
                ..request()
            },
            false,
        ),
    ];
    for (supported, req, allowed) in cases {
        assert_eq!(
            admit(supported, req).is_ok(),
            allowed,
            "{supported} {req:?}"
        );
    }
    assert_eq!(admit(false, request()), Err(Refusal::Unavailable));
}

#[test]
fn stop_gates_refuse_a_held_session_before_and_across_the_boundary() {
    assert_eq!(pre_stop(false), Ok(()));
    assert_eq!(pre_stop(true), Err(Refusal::Stopped));
    assert_eq!(boundary_stop(false), Ok(()));
    assert_eq!(boundary_stop(true), Err(Failure::NativeHumanStop));
}

#[test]
fn first_read_continues_only_for_idle_or_exact_runtime_not_ready() {
    assert_eq!(idle_read("s1", &Ok(idle_payload())), Ok(()));
    assert_eq!(
        idle_read("s1", &Err("Session runtime is not ready".into())),
        Ok(())
    );
    assert_eq!(
        idle_read("s1", &Err("other failure".into())),
        Err(Refusal::RuntimeUnverified)
    );
}

#[test]
fn first_read_refuses_any_occupied_or_foreign_runtime() {
    let mut busy_turn = idle_payload();
    busy_turn["runtime"]["activeTurnId"] = json!("t9");
    let mut busy_kind = idle_payload();
    busy_kind["runtime"]["activeTurnKind"] = json!("prompt");
    let mut pending = idle_payload();
    pending["runtime"]["pendingRequestIds"] = json!(["r1"]);
    let mut not_array = idle_payload();
    not_array["runtime"]["pendingRequestIds"] = Value::Null;
    let mut running = idle_payload();
    running["session"]["status"] = json!("running");
    let mut foreign = idle_payload();
    foreign["session"]["sessionId"] = json!("other");
    for payload in [busy_turn, busy_kind, pending, not_array, running, foreign] {
        assert_eq!(idle_read("s1", &Ok(payload)), Err(Refusal::RuntimeNotIdle));
    }
}

#[test]
fn empty_active_markers_count_as_idle_like_the_js_truthiness() {
    let mut payload = idle_payload();
    payload["runtime"]["activeTurnId"] = json!("");
    payload["runtime"]["activeTurnKind"] = json!(0);
    assert_eq!(idle_read("s1", &Ok(payload)), Ok(()));
}

#[test]
fn settled_prepared_state_is_accepted() {
    assert_eq!(
        prepared(&before(), &idle_payload(), &settled_queue()),
        Ok(())
    );
}

#[test]
fn prepared_runtime_must_be_idle_and_own_the_session() {
    let mut busy = idle_payload();
    busy["runtime"]["activeTurnKind"] = json!("prompt");
    assert_eq!(
        prepared(&before(), &busy, &settled_queue()),
        Err(Failure::RuntimeNotIdle)
    );
    let mut other = idle_payload();
    other["session"]["sessionId"] = json!("other");
    assert_eq!(
        prepared(&before(), &other, &settled_queue()),
        Err(Failure::RuntimeNotIdle)
    );
}

#[test]
fn prepared_queue_must_be_empty_with_a_settled_control_state() {
    let cases: Vec<(&str, Value)> = vec![
        (
            "items",
            json!({"queue":{"items":[{"queueItemId":"q"}],"autoDrain":false}}),
        ),
        ("autoDrain", json!({"queue":{"items":[],"autoDrain":"no"}})),
        ("activeWorks", json!({"control":{"activeWorks":["w"]}})),
        ("apiRetry", json!({"control":{"apiRetry":{"attempt":1}}})),
        ("stopState", json!({"control":{"stopState":"stopping"}})),
        ("canStop", json!({"control":{"canStop":true}})),
        ("phase", json!({"control":{"phase":"running"}})),
        ("ended draft", json!({"control":{"sessionEnded":true}})),
        ("revision", json!({"revision":-1.5})),
    ];
    for (name, patch) in cases {
        let mut queue = settled_queue();
        merge(&mut queue, &patch);
        assert_eq!(
            prepared(&before(), &idle_payload(), &queue),
            Err(Failure::QueueNotEmpty),
            "{name}"
        );
    }
}

#[test]
fn completed_success_is_settled_only_when_the_session_has_ended() {
    let mut ended = settled_queue();
    ended["control"]["phase"] = json!("completedSuccess");
    assert_eq!(
        prepared(&before(), &idle_payload(), &ended),
        Err(Failure::QueueNotEmpty)
    );
    ended["control"]["sessionEnded"] = json!(true);
    assert_eq!(prepared(&before(), &idle_payload(), &ended), Ok(()));
}

#[test]
fn error_phase_with_a_live_session_is_settled() {
    let mut queue = settled_queue();
    queue["control"]["phase"] = json!("error");
    assert_eq!(prepared(&before(), &idle_payload(), &queue), Ok(()));
}

#[test]
fn missing_api_retry_is_not_null_and_fails_the_queue_check() {
    let mut queue = settled_queue();
    queue["control"].as_object_mut().unwrap().remove("apiRetry");
    assert_eq!(
        prepared(&before(), &idle_payload(), &queue),
        Err(Failure::QueueNotEmpty)
    );
}

#[test]
fn model_must_match_the_preflight_selection() {
    let mut runtime = idle_payload();
    runtime["settings"]["model"]["current"]["modelId"] = json!("other");
    assert_eq!(
        prepared(&before(), &runtime, &settled_queue()),
        Err(Failure::ModelChanged)
    );
    let mut missing = idle_payload();
    missing["settings"].as_object_mut().unwrap().remove("model");
    assert_eq!(
        prepared(&before(), &missing, &settled_queue()),
        Err(Failure::ModelChanged)
    );
}

#[test]
fn every_persisted_permission_field_must_match_but_rules_revision_may_grow() {
    let mut grown = idle_payload();
    grown["settings"]["permission"]["rulesRevision"] = json!(3);
    assert_eq!(prepared(&before(), &grown, &settled_queue()), Ok(()));
    let mut changed = idle_payload();
    changed["settings"]["permission"]["mode"] = json!("auto");
    assert_eq!(
        prepared(&before(), &changed, &settled_queue()),
        Err(Failure::PermissionChanged)
    );
    let mut removed = idle_payload();
    removed["settings"]["permission"]
        .as_object_mut()
        .unwrap()
        .remove("mode");
    assert_eq!(
        prepared(&before(), &removed, &settled_queue()),
        Err(Failure::PermissionChanged)
    );
}

#[test]
fn prepared_checks_run_in_the_ts_order_runtime_queue_model_permission() {
    let mut everything_wrong = idle_payload();
    everything_wrong["runtime"]["activeTurnId"] = json!("t9");
    everything_wrong["settings"]["permission"]["mode"] = json!("auto");
    let mut queue = settled_queue();
    queue["queue"]["items"] = json!([{"queueItemId":"q"}]);
    assert_eq!(
        prepared(&before(), &everything_wrong, &queue),
        Err(Failure::RuntimeNotIdle)
    );
    assert_eq!(
        prepared(&before(), &idle_payload(), &queue),
        Err(Failure::QueueNotEmpty)
    );
}

#[test]
fn after_send_keeps_only_a_clean_acceptance() {
    assert_eq!(after_send(true, false), Sent::Keep);
    assert_eq!(after_send(true, true), Sent::AdmissionUnknown);
    assert_eq!(after_send(false, false), Sent::AdmissionUnknown);
}

#[test]
fn refusal_reasons_keep_the_exact_ts_text() {
    assert_eq!(
        Refusal::Unavailable.reason(),
        "ZCode controlled Queue preparation is unavailable for this request."
    );
    assert_eq!(
        Refusal::Stopped.reason(),
        "ZCode session is explicitly stopped."
    );
    assert_eq!(
        Refusal::RuntimeNotIdle.reason(),
        "ZCode current native runtime does not permit idle Queue preparation."
    );
    assert_eq!(
        Refusal::RuntimeUnverified.reason(),
        "ZCode native runtime state is unverified."
    );
    assert_eq!(
        Refusal::Preparation(Failure::ModelChanged).reason(),
        "ZCode Queue preparation refused: model_changed"
    );
    assert_eq!(
        crossed_boundary(Failure::QueueNotEmpty),
        "ZCode Queue preparation crossed the lifecycle boundary: queue_not_empty"
    );
}

/// Shallow object merge used only to build the queue fixtures above.
fn merge(target: &mut Value, patch: &Value) {
    for (key, value) in patch.as_object().unwrap() {
        match (target.get_mut(key), value) {
            (Some(existing), Value::Object(_)) if existing.is_object() => merge(existing, value),
            _ => target[key] = value.clone(),
        }
    }
}
