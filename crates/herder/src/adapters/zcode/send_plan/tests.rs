use super::*;
use serde_json::json;

fn base() -> Request<'static> {
    Request {
        queue: false,
        steer: false,
        durable_queue: false,
        has_images: false,
        recovery_boundary: false,
        held: false,
        pending_permission: None,
    }
}

#[test]
fn route_table() {
    let cases: Vec<(Request<'static>, Result<Route, Refusal<'static>>)> = vec![
        (base(), Ok(Route::Sync)),
        (Request { queue: true, ..base() }, Ok(Route::Queue)),
        (Request { steer: true, ..base() }, Ok(Route::Steer)),
        (Request { has_images: true, ..base() }, Ok(Route::Queue)),
        (Request { recovery_boundary: true, ..base() }, Ok(Route::Queue)),
        (Request { durable_queue: true, ..base() }, Ok(Route::Sync)),
    ];
    for (request, expected) in cases {
        assert_eq!(route(request), expected, "{request:?}");
    }
}

#[test]
fn durable_queue_is_refused_before_any_native_write() {
    let queued = Request { queue: true, durable_queue: true, ..base() };
    assert_eq!(route(queued), Err(Refusal::DurableQueue));
    let held = Request { held: true, ..queued };
    assert_eq!(route(held), Err(Refusal::DurableQueue));
    assert_eq!(Refusal::DurableQueue.reason(), DURABLE_QUEUE_REFUSAL);
}

#[test]
fn pending_permission_precedes_hold() {
    let both = Request { held: true, pending_permission: Some("perm"), ..base() };
    assert_eq!(route(both), Err(Refusal::PendingPermission("perm")));
    let only_hold = Request { held: true, ..base() };
    assert_eq!(route(only_hold), Err(Refusal::Held));
    assert_eq!(Refusal::Held.reason(), HELD_REFUSAL);
    let queued_permission = Request { queue: true, pending_permission: Some("perm"), ..base() };
    assert_eq!(route(queued_permission), Err(Refusal::PendingPermission("perm")));
}

#[test]
fn attachment_payload_table() {
    let ok = json!([{"path":"/a.png","fileName":"a.png","mimeType":"image/png","bytes":3}]);
    let mapped = json!([{"ref":"/a.png","fileName":"a.png","mime":"image/png","bytes":3}]);
    let cases = vec![
        (json!(null), Ok(None)),
        (json!([]), Ok(None)),
        (ok, Ok(Some(mapped))),
        (json!([{"path":"/a.png"}]), Ok(Some(json!([{"ref":"/a.png","fileName":null,"mime":null,"bytes":null}])))),
        (json!([{"path":"/a.png"}, {"path":"  "}]), Err(Fault::Attachment(1))),
        (json!([{"fileName":"x"}]), Err(Fault::Attachment(0))),
        (json!(["/a.png"]), Err(Fault::Attachment(0))),
        (json!("/a.png"), Err(Fault::NotAList)),
    ];
    for (input, expected) in cases {
        assert_eq!(attachment_payload(&input), expected, "{input}");
    }
}

#[test]
fn sync_params_overlay_session_and_input() {
    let params = sync_params(&json!({"workspacePath":"/w","sessionId":"other"}), "s1", "i1", "hi");
    assert_eq!(
        params,
        json!({"workspacePath":"/w","sessionId":"s1","inputId":"i1","content":"hi"})
    );
}

#[test]
fn sync_ack_table() {
    let admitted = |turn, revision| Ok(Admitted { turn_id: turn, state_revision: revision });
    let cases = vec![
        (json!({"accepted":true,"sessionId":"s1","turnId":"t1","stateRevision":7}), admitted(Some("t1".into()), Some(7))),
        (json!({"accepted":true,"turn":{"id":"t2"}}), admitted(Some("t2".into()), None)),
        (json!({"accepted":true,"turnId":"  ","stateRevision":"7"}), admitted(None, None)),
        (json!({"accepted":true}), admitted(None, None)),
        (json!({"accepted":"true"}), Err(AckFault::NotAccepted)),
        (json!({}), Err(AckFault::NotAccepted)),
        (json!({"accepted":true,"sessionId":"s2"}), Err(AckFault::OtherSession)),
    ];
    for (ack, expected) in cases {
        assert_eq!(sync_ack(&ack, "s1"), expected, "{ack}");
    }
}

#[test]
fn inactive_session_detection_table() {
    let cases = [
        ("Session is not active: abc", true),
        ("Session not found: abc", true),
        ("the session is NOT ACTIVE now", true),
        ("Session is not active", true),
        ("Session not founded: x", false),
        ("xSession not found: a", false),
        ("prompt is already running", false),
        ("connection reset", false),
    ];
    for (message, expected) in cases {
        assert_eq!(is_inactive_session(message), expected, "{message}");
    }
}

#[test]
fn sync_failure_resumes_only_inactive_sessions() {
    assert_eq!(after_sync_failure("Session not found: s1"), SyncFailure::Resume);
    assert_eq!(after_sync_failure("boom"), SyncFailure::Fail);
}
