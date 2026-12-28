//! Working-create result for session_create tasks still in progress.

use rmcp::model::CallToolResult;
use serde_json::json;

pub(super) fn pending_create_result(id: &str, session: Option<&str>) -> CallToolResult {
    let mut create = json!({"effect":"pending"});
    if let Some(session) = session {
        create["session_ref"] = json!(session);
    }
    CallToolResult::structured(json!({
        "state":"queued", "effect":"pending", "task_ref":id, "create":create,
        "retry":"safe_same_key"
    }))
}

#[test]
fn pending_exposes_only_a_bound_session() {
    for session in [None, Some("session:bound")] {
        let body = pending_create_result("ticket", session)
            .structured_content
            .unwrap();
        assert_eq!(body["create"]["session_ref"].as_str(), session);
        assert_eq!(body["create"]["effect"], "pending");
        assert_eq!(body["task_ref"], "ticket");
    }
}

/// The answer to a session_create whose task is still working. Once the child session
/// exists the create itself is done: the caller gets the session and reads the
/// first turn through `session_status`, `wait_await` or the parent callback. Before
/// that, the same session_create with the same request_key returns this same task,
/// because the intent is derived from the key.
pub fn working_create_result(task_id: &str, session_ref: Option<&str>) -> CallToolResult {
    match session_ref {
        Some(session_ref) => CallToolResult::structured(json!({
            "create": {"effect": "confirmed", "session_ref": session_ref},
            "prompt": {"effect": "pending", "status": "working"},
            "task_ref": task_id,
        })),
        None => CallToolResult::structured_error(json!({
            "code": "create_pending",
            "effect": "unknown",
            "retry": "safe_same_key",
            "task_ref": task_id,
            "message": "the session_create is admitted and still starting; repeat the same session_create with the same request_key to read its result",
        })),
    }
}
