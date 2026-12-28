use super::*;

/// The inline shape: the hub's failed exec puts the child's JSON only in strings, under
/// `structuredContent.error.message` and `error.receipt.detail`.
fn inline_reply(message: &str, detail: &str) -> Value {
    json!({
        "isError": true,
        "structuredContent": {
            "status": "failed",
            "calls": 1,
            "error": {
                "code": "failed",
                "calls_completed": 1,
                "message": message,
                "receipt": {
                    "status": "failed",
                    "ok": false,
                    "detail": detail,
                    "job_id": "job-1",
                    "target": "mcp:shell:server-100:agent-herder",
                    "tool": "session_create",
                },
            },
            "next_action": "Inspect the error",
        },
    })
}

fn inline_with_child_json(child: &Value) -> Value {
    let text = child.to_string();
    inline_reply(&text, &text)
}

#[test]
fn inline_create_pending_message_keeps_its_code() {
    let child = json!({
        "code": "create_pending",
        "effect": "unknown",
        "message": "the session_create is admitted and still starting; repeat the same session_create with the same request_key to read its result",
        "retry": "safe_same_key",
        "task_ref": "create-operation:29dd",
    });
    assert_eq!(unwrap(inline_with_child_json(&child)), Err("gptadmin_create_pending"));
}

#[test]
fn inline_outcome_unknown_variants_keep_their_code() {
    let direct = json!({"code": "outcome_unknown", "effect": "unknown", "retry": "forbidden"});
    assert_eq!(unwrap(inline_with_child_json(&direct)), Err("gptadmin_outcome_unknown"));
    let diagnostic = json!({
        "create": {"effect": "unknown"},
        "diagnostic": {"code": "outcome_unknown", "effect": "unknown", "retry": "forbidden"},
        "manual_confirmation": {"required": true},
    });
    assert_eq!(unwrap(inline_with_child_json(&diagnostic)), Err("gptadmin_outcome_unknown"));
    let nested_prompt = json!({
        "create": {"effect": "confirmed", "session_ref": "session:x"},
        "prompt": {"effect": "unknown", "code": "outcome_unknown", "retry": "forbidden"},
    });
    assert_eq!(unwrap(inline_with_child_json(&nested_prompt)), Err("gptadmin_outcome_unknown"));
    let nested_prompt_without_code = json!({
        "create": {"effect": "confirmed", "session_ref": "session:x"},
        "prompt": {"effect": "unknown", "retry": "forbidden"},
    });
    assert_eq!(
        unwrap(inline_with_child_json(&nested_prompt_without_code)),
        Err("gptadmin_outcome_unknown")
    );
}

#[test]
fn inline_create_not_sent_is_its_own_code() {
    let child = json!({"code": "create_not_sent", "create": {"effect": "none"}, "prompt": {"effect": "none"}});
    assert_eq!(unwrap(inline_with_child_json(&child)), Err("gptadmin_create_not_sent"));
}

/// Live 27.12, letter agent-herder #257: a full ChatGPT profile was reported as a bare `gptadmin_tool_failed`.
#[test]
fn a_full_chatgpt_profile_is_named_and_not_a_plain_tool_failure() {
    let child = json!({"code": "chatgpt_tab_limit", "create": {"effect": "none"}, "prompt": {"effect": "none"},
        "human_request": {"request_id": "chatgpt-tab-limit:7", "status": "pending", "blockers": []}});
    assert_eq!(unwrap(inline_with_child_json(&child)), Err("gptadmin_chatgpt_tab_limit"));
    let plain = json!({"isError": true, "content": [{"type": "text", "text": child.to_string()}]});
    assert_eq!(unwrap(plain), Err("gptadmin_chatgpt_tab_limit"));
}

#[test]
fn inline_child_json_in_receipt_detail_alone_is_read() {
    let pending = json!({"code": "create_pending", "effect": "unknown", "retry": "safe_same_key"});
    assert_eq!(
        unwrap(inline_reply("relay call failed", &pending.to_string())),
        Err("gptadmin_create_pending")
    );
    let not_sent = json!({"code": "create_not_sent", "create": {"effect": "none"}});
    assert_eq!(
        unwrap(inline_reply("relay call failed", &not_sent.to_string())),
        Err("gptadmin_create_not_sent")
    );
}

#[test]
fn inline_shape_without_top_level_is_error_is_read_the_same() {
    let child = json!({"code": "create_pending", "effect": "unknown", "retry": "safe_same_key"});
    let mut reply = inline_with_child_json(&child);
    reply.as_object_mut().unwrap().remove("isError");
    assert_eq!(unwrap(reply), Err("gptadmin_create_pending"));
}

#[test]
fn inline_failure_without_a_child_code_stays_a_tool_failure() {
    assert_eq!(
        unwrap(inline_reply("relay call failed", "exec failed without JSON")),
        Err("gptadmin_tool_failed")
    );
    let refused = json!({"code": "adapter_refused", "effect": "none", "retry": "forbidden"});
    assert_eq!(unwrap(inline_with_child_json(&refused)), Err("gptadmin_tool_failed"));
}
