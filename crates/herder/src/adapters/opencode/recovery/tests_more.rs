use super::*;

pub(super) const SESSION: &str = "ses_Test123";
pub(super) const KEY: &str = "opencode-recovery:job";
pub(super) const ID: &str =
    "msg_herderauto10ee6dd193ea8daeed2bc4d974093d17ec6a66c38f7b411c83297af74866ebd4";

pub(super) fn model() -> Value {
    json!({"providerID":"fixture","id":"main","variant":"default"})
}

pub(super) fn session(idle: Option<u64>, outcome: Option<&str>) -> Session {
    serde_json::from_value(session_wire(idle, outcome)).unwrap()
}

pub(super) fn session_wire(idle: Option<u64>, outcome: Option<&str>) -> Value {
    json!({
        "id":SESSION,"projectID":"project","model":model(),
        "location":{"directory":"/tmp/recovery-fixture"},
        "outcome": outcome, "time":{"created":100,"updated":1400,"busy":1000,"idle": idle}
    })
}

pub(super) fn input() -> Value {
    json!({"id":"msg_User","type":"user","time":{"created":1010},"text":"fixture"})
}

pub(super) fn model_switch() -> Value {
    json!({"id":"msg_Select","type":"model-switched","time":{"created":900},
           "model":{"providerID":"fixture","id":"main"}})
}

#[test]
fn process_death_requires_dirty_clock_and_unfinished_native_user() {
    let mut recent = vec![input(), model_switch()];
    let observed = derive_observation(session(None, None), &recent, None).unwrap();
    assert_eq!(observed.boundary.failure, RecoveryFailure::Interrupted);
    assert_eq!(observed.boundary.turn_id, "msg_User");
    assert_eq!(observed.boundary.input_item_id, "msg_User");
    assert_eq!(observed.boundary.started_at_ms, 1000);
    let initial = derive_observation(session(None, None), &[input()], None).unwrap();
    assert_eq!(initial.boundary, observed.boundary);
    assert!(
        derive_observation(session(Some(900), Some("succeeded")), &[input()], None).is_none()
    );

    recent.insert(
        0,
        json!({
            "id":"msg_Started","type":"assistant","time":{"created":1020,"firstToken":1021},
            "model":model(),"content":[{"type":"text","text":""}]
        }),
    );
    assert!(derive_observation(session(None, None), &recent, None).is_none());
    assert!(
        derive_observation(session(Some(1040), Some("interrupted")), &recent, None).is_none()
    );
}

#[test]
fn interrupted_backend_keeps_the_same_user_boundary_after_recording_an_aborted_step() {
    let aborted = json!({
        "id": "msg_Aborted", "type": "assistant", "finish": "error",
        "error": {"type": "aborted", "message": "Step interrupted"},
        "time": {"created": 1020, "completed": 1030},
        "model": model(), "content": []
    });
    let baseline =
        derive_observation(session(None, None), &[input(), model_switch()], None).unwrap();
    let mut recent = vec![aborted.clone(), input(), model_switch()];
    let observed = derive_observation(session(None, None), &recent, None).unwrap();
    assert_eq!(observed.boundary, baseline.boundary);
    assert!(
        derive_observation(session(Some(1040), Some("interrupted")), &recent, None).is_none()
    );

    for (field, value) in [
        (
            "content",
            json!([{"type": "text", "text": "already streamed"}]),
        ),
        ("snapshot", json!("recorded-action")),
        ("finish", json!("stop")),
        (
            "time",
            json!({"created": 1020, "completed": 1030, "firstToken": 1021}),
        ),
        ("model", json!({"providerID": "fixture", "id": "different"})),
    ] {
        recent[0] = aborted.clone();
        recent[0][field] = value;
        assert!(
            derive_observation(session(None, None), &recent, None).is_none(),
            "{field} must prevent recovery"
        );
    }
}

pub(super) fn failed_history(error: Value) -> Vec<Value> {
    vec![
        json!({"id":"msg_Idle","type":"idle","time":{"created":1040},"outcome":"failed",
               "error":error}),
        json!({"id":"msg_Failed","type":"assistant","time":{"created":1020,"completed":1035},
               "finish":"error","model":model(),"error":error,"content":[]}),
        input(),
        model_switch(),
    ]
}

#[test]
fn archived_observation_allows_only_busy_boundary() {
    let pending = [input()];
    let failed = failed_history(json!({"type":"provider.internal","status":503}));
    for (idle, outcome, archived, history, expected) in [
        (None, None, Some(1100), pending.as_slice(), true),
        (Some(1040), Some("failed"), Some(1100), failed.as_slice(), false),
        (Some(1040), Some("failed"), None, failed.as_slice(), true),
    ] {
        let mut current = session(idle, outcome);
        current.time.archived = archived;
        assert_eq!(derive_observation(current, history, None).is_some(), expected);
    }
}

#[test]
fn failed_scoped_synthetic_is_the_next_exact_input() {
    let key = format!("opencode-recovery:{}:primary", "a".repeat(64));
    let id = recovery_id(SESSION, &key).unwrap();
    let mut history = failed_history(json!({"type":"provider.internal","status":503}));
    history[2] = json!({"id":id,"sessionID":SESSION,"type":"synthetic",
        "time":{"created":1010},"text":"continue","description":DESCRIPTION,
        "metadata":{"agentHerderInputId":key,"agentHerderSessionId":SESSION,
                    "agentHerderContinuation":CONTINUATION}});
    let observed =
        derive_observation(session(Some(1040), Some("failed")), &history, None).unwrap();
    assert_eq!(observed.boundary.input_item_id, id);
    assert_eq!(observed.boundary.turn_id, "msg_Failed");
    history[2]["metadata"]["agentHerderSessionId"] = json!("ses_other");
    assert!(derive_observation(session(Some(1040), Some("failed")), &history, None).is_none());
    history[2]["metadata"]["agentHerderSessionId"] = json!(SESSION);
    history[2]["metadata"]["agentHerderContinuation"] = json!("other");
    assert!(derive_observation(session(Some(1040), Some("failed")), &history, None).is_none());
}

#[test]
fn failed_recovery_attempts_do_not_refresh_the_last_work() {
    let own = |at: u64| {
        json!({"id":format!("msg_Own{at}"),"type":"synthetic","time":{"created":at},
               "metadata":{"agentHerderInputId":KEY}})
    };
    let empty = |at: u64| {
        json!({"id":format!("msg_Empty{at}"),"type":"assistant","content":[],
               "time":{"created":at,"completed":at + 1}})
    };
    let mut looped = vec![empty(50), own(49), empty(40), own(39)];
    assert_eq!(last_work_at_ms(&looped), None);
    looped.push(input());
    assert_eq!(last_work_at_ms(&looped), Some(1010));
    let answered = json!({"id":"msg_Answer","type":"assistant","time":{"created":30,"completed":35},
        "content":[{"type":"text","text":"done"}]});
    looped.insert(4, answered);
    assert_eq!(last_work_at_ms(&looped), Some(35));
    looped[3]["metadata"]["agentHerderInputId"] = json!("wait-wake:timer");
    assert_eq!(last_work_at_ms(&looped), Some(39));
}

#[test]
fn quota_requires_exact_failed_packet_and_matching_history_model() {
    let error = json!({"type":"provider.quota","status":429,"message":"fixture only"});
    let mut recent = failed_history(error);
    let observed =
        derive_observation(session(Some(1040), Some("failed")), &recent, None).unwrap();
    assert_eq!(observed.boundary.failure, RecoveryFailure::Quota);
    assert_eq!(observed.boundary.turn_id, "msg_Failed");
    recent[1]["model"]["id"] = json!("other");
    assert!(derive_observation(session(Some(1040), Some("failed")), &recent, None).is_none());
    recent[1]["model"] = model();
    recent[0]["error"]["type"] = json!("provider.rate-limit");
    assert!(derive_observation(session(Some(1040), Some("failed")), &recent, None).is_none());
}

#[test]
fn paired_terminal_rate_limit_is_retryable_on_the_observed_model() {
    let observe = |recent: &[Value]| {
        derive_observation(session(Some(1040), Some("failed")), recent, None)
    };
    let error = json!({"type":"provider.rate-limit","status":429,"message":"fixture only"});
    let observed = observe(&failed_history(error)).expect("paired native terminal 429");
    assert_eq!(observed.boundary.failure, RecoveryFailure::Retryable);
    assert_eq!(observed.boundary.turn_id, "msg_Failed");
    assert_eq!(observed.boundary.input_item_id, "msg_User");
    assert_eq!(observed.boundary.provider, "fixture");
    assert_eq!(observed.boundary.model.as_deref(), Some("main"));

    for status in [json!("429"), Value::Null] {
        let error = json!({"type":"provider.rate-limit","status":status});
        assert!(observe(&failed_history(error)).is_none());
    }
    let ordinary_status = json!({"type":"provider.rate-limit","status":503});
    assert_eq!(
        observe(&failed_history(ordinary_status))
            .unwrap()
            .boundary
            .failure,
        RecoveryFailure::Retryable
    );
    let other_http = json!({"type":"provider.rate-limit","status":418});
    assert_eq!(
        observe(&failed_history(other_http))
            .unwrap()
            .boundary
            .failure,
        RecoveryFailure::Retryable
    );
}

#[test]
fn unknown_but_native_terminal_failures_are_retryable_once_on_the_saved_route() {
    for error in [
        json!({"type":"provider.future-error","message":"native terminal failure"}),
        json!({"message":"native terminal failure without a normalized type"}),
    ] {
        let observed = derive_observation(
            session(Some(1040), Some("failed")),
            &failed_history(error),
            None,
        )
        .expect("paired unknown native terminal failure");
        assert_eq!(observed.boundary.failure, RecoveryFailure::Retryable);
        assert_eq!(observed.boundary.provider, "fixture");
        assert_eq!(observed.boundary.model.as_deref(), Some("main"));
    }
    for error in [json!({}), Value::Null] {
        assert!(
            derive_observation(
                session(Some(1040), Some("failed")),
                &failed_history(error),
                None
            )
            .is_none()
        );
    }
}

#[test]
fn a_refused_account_or_model_is_not_a_passing_failure() {
    use RecoveryFailure::{Refused, Retryable};
    for (error, expected) in [
        // Stored by OpenCode on 23 December.
        (
            json!({"type":"provider.auth","status":401,
                   "message":"OpenAI account pool has no usable account credential"}),
            Some(Refused),
        ),
        (json!({"type":"provider.auth"}), Some(Refused)),
        (json!({"type":"provider.unknown","status":404}), Some(Refused)),
        (json!({"status":403}), Some(Refused)),
        (json!({"type":"provider.unknown","status":400}), Some(Retryable)),
        (json!({"type":"provider.internal","status":503}), Some(Retryable)),
        (json!({"type":"provider.rate-limit","status":403}), Some(Retryable)),
    ] {
        assert_eq!(typed_failure(&error), expected, "{error}");
    }
}

#[test]
fn partial_native_answer_with_normalized_timing_and_snapshot_is_recoverable() {
    let error = json!({"message":"provider disconnected after streaming"});
    let mut history = failed_history(error);
    history[1]["content"] = json!([
        {"type":"text","text":"partial answer"},
        {"type":"reasoning","text":"partial reasoning"}
    ]);
    history[1]["time"] =
        json!({"created":1020,"firstToken":1025,"streamed":12,"completed":1035});
    history[1]["snapshot"] = json!("opaque-snapshot-ref");
    let observed = derive_observation(session(Some(1040), Some("failed")), &history, None)
        .expect("terminal error after a partial response");
    assert_eq!(observed.boundary.failure, RecoveryFailure::Retryable);
    assert_eq!(observed.boundary.input_item_id, "msg_User");

    for (path, value) in [
        ("finish", json!("stop")),
        (
            "content",
            json!([{"type":"text","text":"completed answer"}]),
        ),
    ] {
        let mut completed = history.clone();
        if path == "content" {
            completed[1]["finish"] = json!("stop");
        } else {
            completed[1][path] = value;
        }
        assert!(
            derive_observation(session(Some(1040), Some("failed")), &completed, None).is_none()
        );
    }

    assert!(
        derive_observation(session(Some(1040), Some("interrupted")), &history, None).is_none()
    );
    let mut malformed = history;
    malformed[0]["error"] = json!({"message":"different terminal event"});
    assert!(
        derive_observation(session(Some(1040), Some("failed")), &malformed, None).is_none()
    );
}

#[test]
fn terminal_rate_limit_requires_an_elapsed_and_matching_native_retry_delay() {
    let observe = |recent: &[Value]| {
        derive_observation(session(Some(1040), Some("failed")), recent, None)
    };
    let history = |delay: Value| {
        failed_history(json!({
            "type":"provider.rate-limit","status":429,"retryAfterMs":delay
        }))
    };
    let mut recent = history(json!(1000));
    assert!(observe(&recent).is_some());
    recent[0]["error"]["retryAfterMs"] = json!(0);
    assert!(observe(&recent).is_none());
    assert!(observe(&history(json!("malformed"))).is_none());

    let future_delay = u64::MAX - 1040;
    for delay in [
        json!(future_delay),
        json!(u64::MAX),
        json!("1000"),
        json!(-1),
    ] {
        assert!(observe(&history(delay)).is_none());
    }
}

#[test]
fn only_a_matching_native_model_switch_audit_preserves_the_observed_boundary() {
    let mut selected = session(None, None);
    let before =
        derive_observation(session(None, None), &[input(), model_switch()], None).unwrap();
    let target = json!({"providerID":"fixture-two","id":"second"});
    selected.model = read_model(&target);
    let recent = [
        json!({"id":"msg_OwnSwitch","type":"model-switched","time":{"created":1100},
               "model":target,"previous":model()}),
        input(),
        model_switch(),
    ];
    let after = derive_observation(selected, &recent, Some(&before.model)).unwrap();
    assert_eq!(before.boundary, after.boundary);
    assert_eq!(after.model.id, "second");
}

#[test]
fn native_id_matches_the_legacy_formula_and_ack_is_bound_to_payload() {
    assert_eq!(recovery_id(SESSION, KEY).as_deref(), Some(ID));
    assert!(recovery_id(SESSION, "ordinary-request").is_none());
    let row = json!({
        "id":ID,"sessionID":SESSION,"time":{"created":1600},"type":"synthetic","delivery":"queue",
        "payload":{"text":"fixture","description":DESCRIPTION,
                   "metadata":{"agentHerderInputId":KEY,"agentHerderSessionId":SESSION,
                               "agentHerderContinuation":CONTINUATION}}
    });
    assert!(inbox_matches(&row, SESSION, ID, KEY, Some("fixture")));
    assert!(!inbox_matches(&row, SESSION, ID, KEY, Some("changed")));
    assert!(!inbox_matches(&row, "ses_Foreign", ID, KEY, None));
}

