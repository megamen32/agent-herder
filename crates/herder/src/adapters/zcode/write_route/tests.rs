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
