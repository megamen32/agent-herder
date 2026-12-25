//! Unit tests of the pure action decisions.
use super::*;

#[test]
fn bounded_accepts_only_bounded_plain_text() {
    let cases: [(Value, usize, bool); 8] = [
        (json!("k1"), 512, true),
        (json!("  "), 512, false),
        (json!(""), 512, false),
        (json!(7), 512, false),
        (Value::Null, 512, false),
        (json!("a\nb"), 512, false),
        (json!("abcd"), 3, false),
        (json!("abc"), 3, true),
    ];
    for (raw, max, accepted) in cases {
        assert_eq!(bounded("f", &raw, max).is_ok(), accepted, "{raw}");
    }
}

#[test]
fn required_query_needs_a_non_blank_value() {
    assert_eq!(required("hostId", Some(" h1 ")), Ok("h1".to_owned()));
    assert!(required("hostId", Some("  ")).is_err());
    assert!(required("hostId", None).is_err());
}

#[test]
fn parse_stop_takes_optional_host_and_required_key() {
    let cases: [(Value, Option<(Option<&str>, &str)>); 6] = [
        (json!({"inputId": "stop-1", "hostId": "h1"}), Some((Some("h1"), "stop-1"))),
        (json!({"inputId": "stop-1"}), Some((None, "stop-1"))),
        (json!({"inputId": "stop-1", "hostId": null}), Some((None, "stop-1"))),
        (json!({"hostId": "h1"}), None),
        (json!({"inputId": "", "hostId": "h1"}), None),
        (json!({"inputId": "x", "hostId": 3}), None),
    ];
    for (body, expected) in cases {
        let got = parse_stop(&body).ok().map(|s| (s.host_id, s.input_id));
        let want = expected.map(|(h, k)| (h.map(str::to_owned), k.to_owned()));
        assert_eq!(got, want, "{body}");
    }
}

#[test]
fn stop_answer_confirms_only_an_acknowledged_held_stop() {
    let cases = [
        (json!({"hold": "active", "native_interrupt": "acknowledged"}), true, "acknowledged", true),
        (json!({"hold": "active", "native_interrupt": "not_sent"}), false, "not_sent", true),
        (json!({"hold": "active", "native_interrupt": "required_or_reconcile"}), false, "required_or_reconcile", true),
        (json!({"hold": "active"}), false, "required_or_reconcile", true),
        (json!({"hold": "active", "native_interrupt": "surprise"}), false, "required_or_reconcile", true),
        (json!({"native_interrupt": "acknowledged"}), false, "acknowledged", false),
    ];
    for (receipt, ok, native, held) in cases {
        let answer = stop_answer(&receipt, "stop-1", "s1");
        assert_eq!(answer["ok"], ok, "{receipt}");
        assert_eq!(answer["nativeInterrupt"], native, "{receipt}");
        assert_eq!(answer["held"], held, "{receipt}");
        assert_eq!(answer["inputId"], "stop-1");
        assert_eq!(answer["sessionId"], "s1");
    }
}

#[test]
fn stop_args_use_the_input_id_as_request_key() {
    assert_eq!(
        stop_args(&json!("ref-1"), "stop-9"),
        json!({"session_ref": "ref-1", "request_key": "stop-9"})
    );
}

#[test]
fn parse_model_trims_and_rejects_blank() {
    assert_eq!(parse_model(&json!({"model": " gpt-5 "})), Ok("gpt-5".to_owned()));
    assert!(parse_model(&json!({"model": "  "})).is_err());
    assert!(parse_model(&json!({"model": 1})).is_err());
    assert!(parse_model(&json!({})).is_err());
}

#[test]
fn model_answer_is_confirmed_only_by_the_observed_model() {
    let cases = [
        (json!({"observed": {"model": "gpt-5"}}), "gpt-5", true),
        (json!({"observed": {"model": "gpt-4"}}), "gpt-5", false),
        (json!({"message": "applies"}), "gpt-5", false),
    ];
    for (receipt, model, ok) in cases {
        assert_eq!(model_answer(&receipt, model)["ok"], ok, "{receipt}");
    }
}

#[test]
fn parse_tier_accepts_only_the_two_tiers() {
    assert_eq!(parse_tier(&json!({"serviceTier": "fast"})), Ok("fast".to_owned()));
    assert_eq!(parse_tier(&json!({"serviceTier": "normal"})), Ok("normal".to_owned()));
    assert!(parse_tier(&json!({"serviceTier": "turbo"})).is_err());
    assert!(parse_tier(&json!({})).is_err());
}

#[test]
fn tier_answer_is_ok_only_when_the_observed_tier_matches() {
    let cases = [
        (json!({"observed": {"serviceTier": "fast"}}), "fast", true),
        (json!({"observed": {"serviceTier": "normal"}}), "fast", false),
        (json!({}), "fast", false),
    ];
    for (receipt, tier, ok) in cases {
        assert_eq!(tier_answer(&receipt, tier)["ok"], ok, "{receipt}");
    }
}

#[test]
fn tier_state_shows_only_known_tiers() {
    let cases = [
        (json!({"serviceTier": "fast"}), Some("fast")),
        (json!({"serviceTier": "bogus"}), None),
        (json!({}), None),
    ];
    for (row, tier) in cases {
        let state = tier_state(&row, "s1");
        assert_eq!(state["serviceTier"].as_str(), tier, "{row}");
        assert_eq!(state["canSet"], true);
        assert_eq!(state["appliesTo"], "subsequent-turns");
    }
}

#[test]
fn mode_change_validation_requires_every_field() {
    let full = json!({"hostId": "h", "inputId": "i", "expectedCurrentMode": "a", "mode": "b"});
    assert!(parse_mode_change(&full).is_ok());
    for field in ["hostId", "inputId", "expectedCurrentMode", "mode"] {
        let mut body = full.clone();
        body[field] = json!("");
        assert!(parse_mode_change(&body).is_err(), "{field}");
    }
}

#[test]
fn parse_respond_maps_decisions_and_refuses_remember() {
    let cases = [
        (json!({"hostId": "h", "response": "allow", "remember": false}), Some("allow")),
        (json!({"hostId": "h", "response": "deny"}), Some("deny")),
        (json!({"hostId": "h", "response": "allow", "remember": true}), None),
        (json!({"hostId": "h", "response": "maybe"}), None),
        (json!({"response": "allow"}), None),
    ];
    for (body, decision) in cases {
        let got = parse_respond(&body).ok().map(|r| r.decision);
        assert_eq!(got, decision, "{body}");
    }
}

#[test]
fn respond_args_key_is_stable_per_request_and_decision() {
    assert_eq!(respond_args("p1", "allow"), respond_args("p1", "allow"));
    assert_ne!(respond_args("p1", "allow"), respond_args("p1", "deny"));
    assert_eq!(respond_args("p1", "allow")["request_key"], "permission:p1:allow");
}

#[test]
fn write_failure_separates_not_attempted_from_unknown() {
    let cases = [
        (StatusCode::NOT_IMPLEMENTED, json!({}), StatusCode::SERVICE_UNAVAILABLE, "not_attempted"),
        (StatusCode::CONFLICT, json!({"error": "unauthorized", "admissionUnknown": false}), StatusCode::CONFLICT, "not_attempted"),
        (StatusCode::CONFLICT, json!({"error": "stop_unavailable", "admissionUnknown": true}), StatusCode::BAD_GATEWAY, "unknown"),
    ];
    for (status, body, want_status, want_state) in cases {
        let (got_status, answer) = write_failure(status, &body);
        assert_eq!(got_status, want_status, "{body}");
        assert_eq!(answer["state"], want_state, "{body}");
        assert_eq!(answer["ok"], false);
    }
}

#[test]
fn label_query_needs_session_and_harness() {
    assert_eq!(label_query(Some("s"), Some("codex")), Ok(("s".to_owned(), "codex".to_owned())));
    assert!(label_query(Some("s"), None).is_err());
    assert!(label_query(None, Some("codex")).is_err());
    assert!(label_query(Some(" "), Some("codex")).is_err());
}

#[test]
fn queued_edit_needs_both_texts() {
    assert!(queued_edit_check(&json!({"expectedMessage": "a", "message": "b"})).is_ok());
    assert!(queued_edit_check(&json!({"expectedMessage": "a"})).is_err());
    assert!(queued_edit_check(&json!({"expectedMessage": 1, "message": "b"})).is_err());
}

#[test]
fn parse_queue_resume_requires_safe_revision() {
    let cases = [
        (json!({"hostId": "h", "inputId": "i", "expectedRevision": 3}), true),
        (json!({"hostId": "h", "inputId": "i", "expectedRevision": -1}), false),
        (json!({"hostId": "h", "inputId": "i", "expectedRevision": "3"}), false),
        (json!({"hostId": "h", "inputId": "i", "expectedRevision": 9007199254740992u64}), false),
        (json!({"inputId": "i", "expectedRevision": 1}), false),
    ];
    for (body, ok) in cases {
        assert_eq!(parse_queue_resume(&body).is_ok(), ok, "{body}");
    }
}

#[test]
fn queue_resume_answer_maps_owner_status() {
    let request = QueueResume { host_id: "h".into(), input_id: "i1".into(), expected_revision: 7 };
    let target = queue_get_args("h", "s");
    let native = json!({"autoDrain":true,"baseRevision":8,"pendingCount":0,"loaded":true,"capability":"setAutoDrain","nativeState":"completedSuccess","oldestQueueItemId":null});
    let cases = [
        (json!({"state":"unknown"}), "unknown"),
        (json!({"state":"queued","outcome":"accepted","nativeState":native}), "accepted"),
        (json!({"state":"not_attempted","outcome":"stale-no-write","nonRetryable":false}), "not_attempted"),
        (json!({"state":"not_attempted","outcome":"stale-no-write"}), "unknown"),
        (json!({"state":"not_attempted","outcome":"not-submitted","nonRetryable":false}), "not_attempted"),
        (json!({"state":"not_attempted","outcome":"not-submitted","nonRetryable":"true"}), "unknown"),
        (json!({"state":"not_attempted","nonRetryable":false}), "not_attempted"),
        (json!({"status":"accepted","state":native}), "accepted"),
        (json!({"status":"accepted","state":{}}), "unknown"),
        (json!({"status":"stale-no-write"}), "unknown"),
        (json!({"status":"stale-no-write","ok":false}), "not_attempted"),
        (json!({"status":"not-submitted","ok":true}), "unknown"),
        (json!({"status":"not-submitted","outcome":{},"ok":false}), "unknown"),
        (json!({"status":"accepted","outcome":"not-submitted","state":native,"ok":false}), "unknown"),
        (json!({"status":"other"}), "unknown"),
        (json!({}), "unknown"),
    ];
    for (mut core, state) in cases {
        core["target"] = target.clone(); core["inputId"] = json!("i1");
        let (status, answer) = queue_resume_answer(&core, &request, "s");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer["state"], state, "{core}");
        assert_eq!(answer["inputId"], "i1");
        assert_eq!(answer["target"], target);
        assert!(answer.get("job").is_none());
    }
    let (_, no_identity) = queue_resume_answer(&json!({"state":"queued","outcome":"accepted","nativeState":native}), &request, "s");
    assert_eq!(no_identity["state"],"unknown");
    assert!(no_identity.get("nativeState").is_none());
}

#[test]
fn queue_args_are_exact_zcode_targets() {
    let request = QueueResume { host_id: "h".into(), input_id: "i".into(), expected_revision: 4 };
    assert_eq!(queue_get_args("h", "s"), json!({"hostId": "h", "harness": "zcode", "sessionId": "s"}));
    assert_eq!(
        queue_resume_args(&request, "s"),
        json!({"hostId": "h", "harness": "zcode", "sessionId": "s", "inputId": "i", "expectedRevision": 4})
    );
}

#[test]
fn parse_exec_put_checks_revision_and_mode() {
    let cases = [
        (json!({"hostId": "h", "expectedRevision": 0, "mode": "smart"}), true),
        (json!({"hostId": "h", "expectedRevision": 0, "mode": "off"}), true),
        (json!({"hostId": "h", "expectedRevision": 0, "mode": "yolo"}), false),
        (json!({"hostId": "h", "expectedRevision": -2, "mode": "smart"}), false),
        (json!({"expectedRevision": 0, "mode": "smart"}), false),
    ];
    for (body, ok) in cases {
        assert_eq!(parse_exec_put(&body).is_ok(), ok, "{body}");
    }
}
