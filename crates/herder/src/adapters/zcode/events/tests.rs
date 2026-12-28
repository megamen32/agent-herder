use super::*;
use serde_json::{json, to_value};

#[test]
fn native_types_map_to_kind_and_status() {
    let cases: &[(&str, EventKind, Option<AgentStatus>)] = &[
        (
            "task.started",
            EventKind::TurnStarted,
            Some(AgentStatus::Running),
        ),
        (
            "turn.running",
            EventKind::TurnStarted,
            Some(AgentStatus::Running),
        ),
        (
            "turn.begin",
            EventKind::TurnStarted,
            Some(AgentStatus::Running),
        ),
        (
            "turn.completed",
            EventKind::TurnCompleted,
            Some(AgentStatus::Idle),
        ),
        (
            "task.success",
            EventKind::TurnCompleted,
            Some(AgentStatus::Idle),
        ),
        (
            "turn.error",
            EventKind::TurnFailed,
            Some(AgentStatus::Error),
        ),
        (
            "task.failed",
            EventKind::TurnFailed,
            Some(AgentStatus::Error),
        ),
        (
            "permission.request",
            EventKind::PermissionRequested,
            Some(AgentStatus::NeedsInput),
        ),
        (
            "elicitation.request",
            EventKind::PermissionRequested,
            Some(AgentStatus::NeedsInput),
        ),
        (
            "permission.response",
            EventKind::PermissionResolved,
            Some(AgentStatus::Running),
        ),
        (
            "elicitation.response",
            EventKind::PermissionResolved,
            Some(AgentStatus::Running),
        ),
        ("agent.message.delta", EventKind::MessageUpdated, None),
        ("tool.call", EventKind::MessageUpdated, None),
        ("session.closed", EventKind::SessionDeleted, None),
        ("session.deleted", EventKind::SessionDeleted, None),
        ("workspace.changed", EventKind::SessionUpdated, None),
        ("task.event", EventKind::SessionUpdated, None),
    ];
    for (native, kind, status) in cases {
        assert_eq!(classify(native), (kind.clone(), status.clone()), "{native}");
    }
}

#[test]
fn snapshot_and_unknown_envelopes_are_not_events() {
    assert!(normalize("ses_a", &json!({"type":"snapshot","eventId":"e"}), "T").is_none());
    assert!(normalize("ses_a", &json!({"type":"session.event","event":"x"}), "T").is_some());
}

#[test]
fn session_event_envelope_keeps_native_identity() {
    let payload = json!({"type":"session.event","event":{
        "type":"turn.started","eventId":"e1","seq":7,"turnId":"t1",
        "timestamp":"2026-12-20T10:00:00Z",
        "payload":{"inputId":"in1","messageId":"m1","inputSource":"herder"}}});
    assert_eq!(
        to_value(normalize("ses_a", &payload, "FALLBACK").unwrap()).unwrap(),
        json!({"kind":"turn.started","harness":"zcode","sessionId":"ses_a",
            "at":"2026-12-20T10:00:00.000Z","nativeType":"turn.started","status":"running",
            "data":{"nativeType":"turn.started","inputId":"in1","nativeEventId":"e1",
                "turnId":"t1","nativeEventSeq":7,"messageId":"m1","inputSource":"herder"}})
    );
}

#[test]
fn bare_native_event_uses_fallback_time_and_result_type() {
    let payload =
        json!({"type":"turn.completed","eventId":"e2","payload":{"resultType":"cancelled"}});
    assert_eq!(
        to_value(normalize("ses_b", &payload, "FALLBACK").unwrap()).unwrap(),
        json!({"kind":"turn.completed","harness":"zcode","sessionId":"ses_b",
            "at":"FALLBACK","nativeType":"turn.completed","status":"idle",
            "data":{"nativeType":"turn.completed","nativeEventId":"e2","nativeResultType":"cancelled"}})
    );
}

#[test]
fn untyped_payload_is_a_generic_task_event_and_compaction_is_marked() {
    let plain = normalize("ses_c", &json!({"inputId":"in9"}), "FALLBACK").unwrap();
    assert_eq!(plain.native_type.as_deref(), Some("task.event"));
    assert_eq!(plain.kind, EventKind::SessionUpdated);
    let compact = json!({"type":"turn.started","eventId":"e3","payload":{"kind":"compact"}});
    let data = normalize("ses_c", &compact, "FALLBACK")
        .unwrap()
        .data
        .unwrap();
    assert_eq!(data["maintenance"], json!("compact"));
}

#[test]
fn timestamps_accept_epoch_millis_and_fall_back_on_garbage() {
    let millis = json!({"type":"turn.started","eventId":"e4","timestamp":1798000000000u64});
    assert_eq!(
        normalize("ses_d", &millis, "FALLBACK")
            .unwrap()
            .at
            .as_deref(),
        Some("2026-12-23T04:26:40.000Z")
    );
    let bad = json!({"type":"turn.started","eventId":"e5","timestamp":"not a time"});
    assert_eq!(
        normalize("ses_d", &bad, "FALLBACK").unwrap().at.as_deref(),
        Some("FALLBACK")
    );
}

#[test]
fn lifecycle_events_carry_transport_and_optional_error() {
    assert_eq!(
        to_value(connected("T")).unwrap(),
        json!({"kind":"process.connected","harness":"zcode","at":"T","data":{"transport":"app-server-events"}})
    );
    assert_eq!(
        to_value(disconnected("T", Some("boom"))).unwrap(),
        json!({"kind":"process.disconnected","harness":"zcode","at":"T",
            "data":{"transport":"app-server-events","error":"boom"}})
    );
    assert_eq!(
        to_value(disconnected("T", None)).unwrap()["data"],
        json!({"transport":"app-server-events"})
    );
}

#[test]
fn listen_targets_are_active_unique_and_sorted() {
    let rows = [
        ("b".to_string(), AgentStatus::Running),
        ("a".to_string(), AgentStatus::Idle),
        ("a".to_string(), AgentStatus::NeedsInput),
        ("c".to_string(), AgentStatus::Stopped),
        (String::new(), AgentStatus::Running),
    ];
    assert_eq!(
        listen_targets(&rows),
        vec!["a".to_string(), "b".to_string()]
    );
    assert!(listen_targets(&[]).is_empty());
}

#[test]
fn baseline_is_the_native_event_sequence_or_zero() {
    assert_eq!(baseline_seq(&json!({"runtime":{"eventSeq":42}})), 42);
    assert_eq!(baseline_seq(&json!({})), 0);
    assert_eq!(baseline_seq(&json!({"runtime":{"eventSeq":"7"}})), 0);
    assert_eq!(baseline_seq(&json!({"runtime":{"eventSeq":-1}})), 0);
}

#[test]
fn listen_args_use_only_the_native_workspace_fields() {
    let ws = json!({"workspacePath":"/w","workspaceIdentity":"id","workspaceKey":"k"});
    assert_eq!(
        listen_args("ses_a", &ws, 42),
        json!({"workspacePath":"/w","workspaceIdentity":"id","sessionId":"ses_a",
            "deliveryKind":"replayable","afterSeq":42,"includeSnapshot":true})
    );
}

#[test]
fn a_session_gets_one_listener_even_when_registered_twice() {
    let registered = vec!["s1".to_owned(), "s2".to_owned()];
    let cases = [
        ("s3", true),
        ("s1", false),
        ("s2", false),
        ("", false),
        ("   ", false),
    ];
    for (id, expected) in cases {
        assert_eq!(needs_listener(&registered, id), expected, "{id:?}");
    }
    assert!(needs_listener(&[], "s1"));
}
