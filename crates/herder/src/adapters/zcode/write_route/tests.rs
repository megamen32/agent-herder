use super::*;
use serde_json::json;

#[test]
fn route_keeps_the_send_plan_order_for_each_option_set() {
    let cases: Vec<(Value, bool, Option<&str>, Result<Route, Refusal<'_>>)> = vec![
        (json!({}), false, None, Ok(Route::Sync)),
        (json!({"queue": true}), false, None, Ok(Route::Queue)),
        (json!({"steer": true}), false, None, Ok(Route::Steer)),
        (
            json!({"images": [{"path": "/a.png"}]}),
            false,
            None,
            Ok(Route::Queue),
        ),
        (json!({"images": []}), false, None, Ok(Route::Sync)),
        (
            json!({"recoveryBoundary": {"turnId": "t"}, "queue": true}),
            false,
            None,
            Ok(Route::Queue),
        ),
        (
            json!({"queue": true, "durableUserDelivery": {"mode": "queue"}}),
            false,
            None,
            Err(Refusal::DurableQueue),
        ),
        (
            json!({"durableUserDelivery": {"mode": "queue"}}),
            false,
            None,
            Ok(Route::Sync),
        ),
        (json!({}), true, None, Err(Refusal::Held)),
        (
            json!({}),
            false,
            Some("wait"),
            Err(Refusal::PendingPermission("wait")),
        ),
        (
            json!({"queue": true}),
            true,
            Some("wait"),
            Err(Refusal::PendingPermission("wait")),
        ),
    ];
    for (options, held, permission, expected) in cases {
        assert_eq!(route(&options, held, permission), expected, "{options}");
    }
}

#[test]
fn request_reads_only_exact_boolean_and_array_flags() {
    let r = request(
        &json!({"queue": "yes", "steer": 1, "images": "x"}),
        false,
        None,
    );
    assert!(!r.queue && !r.steer && !r.has_images);
    assert!(!r.durable_queue && !r.recovery_boundary);
    assert!(!request(&json!({"recoveryBoundary": null}), false, None).recovery_boundary);
}

#[test]
fn command_input_prefixes_every_non_human_origin_once() {
    assert_eq!(command_input(&json!("human"), "i"), "i");
    assert_eq!(
        command_input(&json!("automation"), "i"),
        "agent-herder:auto:i"
    );
    assert_eq!(command_input(&Value::Null, "i"), "agent-herder:auto:i");
    assert_eq!(
        command_input(&json!("automation"), "agent-herder:auto:i"),
        "agent-herder:auto:i"
    );
}

#[test]
fn writes_need_the_rust_owner_and_the_started_generation() {
    assert!(writable(Backend::Rust, 3, 3));
    assert!(!writable(Backend::Ts, 3, 3));
    assert!(!writable(Backend::Rust, 4, 3));
}

#[test]
fn admitted_reply_carries_only_confirmed_fields() {
    let plain = admitted(
        "i",
        &Admitted {
            turn_id: None,
            state_revision: None,
        },
    );
    assert_eq!(
        plain,
        json!({"ok": true, "admitted": true, "inputId": "i", "pending": false, "nonRetryable": true})
    );
    let full = admitted(
        "i",
        &Admitted {
            turn_id: Some("t".into()),
            state_revision: Some(5),
        },
    );
    assert_eq!(full["turnId"], "t");
    assert_eq!(full["acceptedStateRevision"], 5);
}

#[test]
fn workspace_names_the_cwd_three_ways_like_the_writer() {
    assert_eq!(
        workspace("/w"),
        json!({"workspacePath": "/w", "workspaceIdentity": "/w", "workspaceKey": "/w"})
    );
}

#[test]
fn empty_images_are_dropped_and_non_empty_images_are_kept() {
    let cases = [
        (json!({"message": "m", "images": []}), json!({"message": "m"})),
        (json!({"images": [{"path": "/a.png"}]}), json!({"images": [{"path": "/a.png"}]})),
        (json!({"queue": true}), json!({"queue": true})),
        (json!({"images": null}), json!({"images": null})),
        (Value::Null, Value::Null),
    ];
    for (raw, expected) in cases {
        assert_eq!(normalize_options(&raw), expected, "{raw}");
    }
}

#[test]
fn plan_table_covers_routes_attachments_and_sync_arguments() {
    let sync = |command: &str| Plan::Sync {
        input: "i1".into(),
        content: "hi".into(),
        command: command.into(),
    };
    let cases: Vec<(Value, bool, Option<&str>, Result<Plan, Reject>)> = vec![
        (json!({"inputId": "i1", "message": "hi"}), false, None, Ok(sync("agent-herder:auto:i1"))),
        (
            json!({"inputId": "i1", "message": "hi", "origin": "automation"}),
            false,
            None,
            Ok(sync("agent-herder:auto:i1")),
        ),
        (
            json!({"inputId": "i1", "message": "hi", "origin": "human"}),
            false,
            None,
            Ok(sync("i1")),
        ),
        (json!({"inputId": "i1", "message": "hi", "queue": true}), false, None, Ok(Plan::Writer)),
        (json!({"inputId": "i1", "message": "hi", "steer": true}), false, None, Ok(Plan::Writer)),
        (json!({"inputId": "i1", "message": "hi", "images": []}), false, None, Ok(sync("agent-herder:auto:i1"))),
        (json!({"inputId": "i1", "message": "hi", "images": [{"path": "/a.png"}]}), false, None, Ok(Plan::Writer)),
        (json!({"message": "hi"}), false, None, Err(Reject::Invalid)),
        (json!({"inputId": "  ", "message": "hi"}), false, None, Err(Reject::Invalid)),
        (json!({"inputId": "i1"}), false, None, Err(Reject::Invalid)),
        (json!({"inputId": "i1", "message": "   "}), false, None, Err(Reject::Invalid)),
        (
            json!({"inputId": "i1", "message": "hi"}),
            true,
            None,
            Err(Reject::Route(crate::adapters::zcode::send_sync::HELD_REFUSAL.into())),
        ),
        (
            json!({"inputId": "i1", "message": "hi"}),
            false,
            Some("wait"),
            Err(Reject::Route("wait".into())),
        ),
        (
            json!({"inputId": "i1", "message": "hi", "queue": true, "durableUserDelivery": {"mode": "queue"}}),
            false,
            None,
            Err(Reject::Route(crate::adapters::zcode::send_plan::DURABLE_QUEUE_REFUSAL.into())),
        ),
    ];
    for (options, held, permission, expected) in cases {
        assert_eq!(plan(&options, held, permission), expected, "{options}");
    }
}

#[test]
fn settle_records_definitive_outcomes_and_leaves_ambiguous_ones_pending() {
    use crate::adapters::zcode::send_plan::Admitted;
    use crate::adapters::zcode::send_sync::{OTHER_SESSION, OUTCOME_UNKNOWN};
    let admitted = Outcome::Admitted(Admitted { turn_id: None, state_revision: None });
    assert!(matches!(settle(&admitted), Settle::Record(_)));
    assert!(matches!(settle(&Outcome::Refused("held".into())), Settle::Record(_)));
    assert!(matches!(settle(&Outcome::Failed("boom".into())), Settle::Record(_)));
    assert_eq!(settle(&Outcome::Failed(OUTCOME_UNKNOWN.into())), Settle::Pending);
    assert_eq!(settle(&Outcome::Failed(OTHER_SESSION.into())), Settle::Pending);
}

#[test]
fn residency_sends_a_cold_queue_to_the_handoff_and_refuses_the_rest() {
    let queued = Plan::Writer;
    let sync = Plan::Sync {
        input: "i".into(),
        content: "c".into(),
        command: "i".into(),
    };
    let cases = [
        (Load::Loaded, true, &queued, Residency::Live),
        (Load::Loaded, true, &sync, Residency::Live),
        (Load::Loaded, false, &queued, Residency::Live),
        (Load::NotReady, true, &queued, Residency::ColdHandoff),
        (Load::NotReady, false, &queued, Residency::Refused(COLD_UNAVAILABLE)),
        (Load::NotReady, true, &sync, Residency::Refused(COLD_UNAVAILABLE)),
        (Load::Unreadable, true, &queued, Residency::Refused(LOAD_UNREADABLE)),
    ];
    for (load, wired, plan, expected) in cases {
        assert_eq!(residency(load, wired, plan), expected, "{load:?} wired={wired} {plan:?}");
    }
}

#[test]
fn cold_request_reads_the_truthy_fields_as_the_ts_gate_does() {
    let options = json!({"queue": true, "inputId": "i1", "message": "m"});
    let request = cold_request(&options);
    assert_eq!(request.queue, true);
    assert_eq!(request.steer, false);
    assert_eq!(request.input_id, Some("i1"));
    assert!(!request.durable_delivery && !request.recovery_boundary);

    let flagged_options = json!({"queue": true, "steer": true, "inputId": "i1",
        "durableUserDelivery": {"mode": "queue"}, "recoveryBoundary": {"turnId": "t"}});
    let flagged = cold_request(&flagged_options);
    assert!(flagged.steer && flagged.durable_delivery && flagged.recovery_boundary);

    // A falsy marker is not a durable or recovery request; a non-string id has no input id.
    let falsy_options = json!({"queue": "yes", "inputId": 7, "durableUserDelivery": false,
        "recoveryBoundary": null});
    let falsy = cold_request(&falsy_options);
    assert!(!falsy.queue && falsy.input_id.is_none());
    assert!(!falsy.durable_delivery && !falsy.recovery_boundary);
}

#[test]
fn a_live_read_splits_into_residency_and_the_pending_permission() {
    let cases = [
        (Live::Ready(None), (Load::Loaded, None)),
        (Live::Ready(Some("approve".into())), (Load::Loaded, Some("approve".into()))),
        (Live::NotReady, (Load::NotReady, None)),
        (Live::Unreadable, (Load::Unreadable, None)),
    ];
    for (live, expected) in cases {
        assert_eq!(live.clone().split(), expected, "{live:?}");
    }
}

#[test]
fn delivery_shape_accepts_only_the_ts_delivery_input() {
    let ok = json!({"inputId": "p1", "message": "hi", "queue": true});
    let cases = [
        (ok.clone(), true),
        (json!({"inputId": "p1", "message": "hi", "queue": false}), true),
        (json!({"inputId": "p1", "message": "hi", "queue": true, "steer": false}), true),
        (json!({"inputId": "p1", "message": "hi", "queue": false, "steer": true}), true),
        (json!({"inputId": "p1", "message": "hi", "queue": true, "steer": true}), false),
        (json!({"inputId": "p1", "message": "hi", "queue": false, "start": true}), false),
        (json!({"inputId": "p1", "message": "hi", "queue": true, "start": false}), true),
        (json!({"inputId": "p1", "message": "hi"}), false),
        (json!({"inputId": "p1", "message": "hi", "queue": "yes"}), false),
        (json!({"inputId": "p1", "message": "hi", "queue": true, "steer": null}), false),
        (json!({"message": "hi", "queue": false}), false),
        (json!({"inputId": " ", "message": "hi", "queue": true}), false),
        (json!({"inputId": "p1", "message": "", "queue": true}), false),
        (json!({"inputId": "p1", "queue": true}), false),
        (Value::Null, false),
    ];
    for (options, expected) in cases {
        assert_eq!(delivery_shape(&options), expected, "{options}");
    }
}

#[test]
fn session_cwd_prefers_the_draft_then_the_native_directory_then_the_default() {
    let cases: Vec<(Option<&str>, Option<&str>, Option<&str>, Result<&str, bool>)> = vec![
        (Some("/a"), Some("/b"), None, Ok("/a")),
        (None, Some("/b"), None, Ok("/b")),
        (None, Some(""), None, Ok("/default")),
        (None, None, None, Ok("/default")),
        (Some("/a"), None, Some("/a"), Ok("/a")),
        (None, Some("/b"), Some("/b"), Ok("/b")),
        (None, Some("/b"), Some("/c"), Err(true)),
        (Some("/a"), None, Some("/default"), Err(true)),
    ];
    for (draft, native, requested, expected) in cases {
        let got = session_cwd(draft, native, "/default", requested);
        match expected {
            Ok(dir) => assert_eq!(got.as_deref(), Ok(dir), "{draft:?} {native:?} {requested:?}"),
            Err(_) => {
                let reason = got.expect_err("a mismatched cwd is refused");
                assert!(reason.contains("не совпадает"), "{reason}");
            }
        }
    }
}

#[test]
fn active_turn_only_is_dropped_where_it_adds_nothing() {
    let cases = [
        (json!({"queue": true, "activeTurnOnly": false}), json!({"queue": true})),
        (json!({"queue": false, "activeTurnOnly": false}), json!({"queue": false})),
        (json!({"steer": true, "activeTurnOnly": true}), json!({"steer": true})),
        (
            json!({"queue": true, "activeTurnOnly": true}),
            json!({"queue": true, "activeTurnOnly": true}),
        ),
    ];
    for (options, want) in cases {
        assert_eq!(normalize_options(&options), want, "{options}");
    }
}

#[test]
fn a_queued_write_names_the_option_it_does_not_support() {
    let options = json!({"queue": true, "message": "m", "inputId": "i", "serviceTier": "fast"});
    let Err(Reject::Route(reason)) = plan(&options, false, None) else {
        panic!("expected a refusal");
    };
    assert!(reason.contains("serviceTier"), "{reason}");
    let known = json!({"queue": true, "message": "m", "inputId": "i", "origin": "automation"});
    assert_eq!(plan(&known, false, None), Ok(Plan::Writer));
}
