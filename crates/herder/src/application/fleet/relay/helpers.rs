use super::*;

pub(super) fn is_event_stream(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"))
}

/// Pure: instruction context from a RAW tools/call result, before `unwrap`.
/// Live hub 1250 nests `context` in `structuredContent` beside a `response`
/// object, which `unwrap` would descend into and lose. Order: structuredContent
/// context, structuredContent instructions context, then the already-unwrapped
/// shapes (top-level context, top-level instructions context). A failed status
/// or isError at the result or structuredContent level is a tool failure.
pub(super) fn raw_instruction_context(reply: &Value) -> Result<String, &'static str> {
    if super::super::is_unknown_tool_response(reply) {
        return Err(super::super::LEGACY_TOOL_REQUIRED);
    }
    let structured = &reply["structuredContent"];
    if reply["isError"] == true
        || reply["status"] == "failed"
        || structured["isError"] == true
        || structured["status"] == "failed"
    {
        return Err("gptadmin_tool_failed");
    }
    [
        structured,
        &structured["instructions"],
        reply,
        &reply["instructions"],
    ]
    .into_iter()
    .find_map(|source| source.get("context").and_then(Value::as_str))
    .map(str::to_owned)
    .ok_or("gptadmin_instruction_context_missing")
}

/// Next step for the instruction context. The context comes from `schema` first;
/// anything else (failure, no context) falls back to `search` with a non-empty
/// query. Hub 1250 rejects `search {}` ("query must contain 1..256 bytes"), so
/// the empty-argument form is not used any more.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ContextStep {
    Use(String),
    TrySearch,
}

pub(super) fn context_step_after_schema(schema: &Result<Value, &'static str>) -> ContextStep {
    match schema.as_ref().ok().and_then(|reply| raw_instruction_context(reply).ok()) {
        Some(context) => ContextStep::Use(context),
        None => ContextStep::TrySearch,
    }
}

pub(super) fn context_from_search(
    search: &Result<Value, &'static str>,
) -> Result<String, &'static str> {
    match search {
        Ok(reply) => raw_instruction_context(reply),
        Err(code) => Err(code),
    }
}

pub(super) fn exec_arguments(code: String, context: String) -> Value {
    json!({"code":code,"timeout_ms":30000,"max_output_bytes":65536,"context":context})
}

/// Pure: the relay code for a failed tool reply. The hub puts its structured code in the first
/// JSON text block or in `structuredContent`; the code is kept so callers can tell an unsettled
/// create (retry the same key) from an unknown outcome (confirm manually), not a plain failure.
pub(super) fn tool_failure_code(value: &Value) -> &'static str {
    let payload = failure_payload(value);
    let diagnostic = if payload["diagnostic"].is_object() {
        &payload["diagnostic"]
    } else {
        &payload
    };
    use crate::application::fleet::compat;
    if payload["code"] == compat::UPDATE_LOCAL {
        compat::UPDATE_LOCAL
    } else if payload["code"] == compat::UPDATE_REMOTE {
        compat::UPDATE_REMOTE
    } else if payload["code"] == "create_pending" {
        "gptadmin_create_pending"
    } else if payload["code"] == "outcome_unknown"
        || diagnostic["code"] == "outcome_unknown"
        || (diagnostic["effect"] == "unknown" && diagnostic["retry"] == "forbidden")
        || is_prompt_outcome_unknown(&payload["prompt"])
    {
        "gptadmin_outcome_unknown"
    } else if payload["code"] == "create_not_sent" {
        "gptadmin_create_not_sent"
    } else if payload["code"] == "chatgpt_tab_limit" {
        // Nothing was sent: the profile had no tab herder could close.
        "gptadmin_chatgpt_tab_limit"
    } else {
        "gptadmin_tool_failed"
    }
}

/// Pure: the first prompt's outcome, nested under `prompt` beside a confirmed create, is unknown
/// when it carries the outcome_unknown code or an unknown effect that must not be retried.
fn is_prompt_outcome_unknown(prompt: &Value) -> bool {
    prompt["code"] == "outcome_unknown"
        || (prompt["effect"] == "unknown" && prompt["retry"] == "forbidden")
}

/// Pure: the structured payload of a failed reply, in order: `structuredContent`, the single JSON
/// text block, then the reply itself. An inline failed exec carries the child's own JSON only as a
/// string under `error.message` or `error.receipt.detail`; that object is the payload when it parses.
fn failure_payload(value: &Value) -> Value {
    let base = if value["structuredContent"].is_object() {
        value["structuredContent"].clone()
    } else {
        let text = value.pointer("/content/0/text").and_then(Value::as_str);
        match text.and_then(|text| serde_json::from_str::<Value>(text).ok()) {
            Some(parsed) if parsed.is_object() => parsed,
            _ => value.clone(),
        }
    };
    nested_error_payload(&base).unwrap_or(base)
}

/// Pure: the child's JSON object carried as a string in `error.message`, else in `error.receipt.detail`.
fn nested_error_payload(envelope: &Value) -> Option<Value> {
    let error = &envelope["error"];
    if !error.is_object() {
        return None;
    }
    [&error["message"], &error["receipt"]["detail"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find_map(|text| serde_json::from_str::<Value>(text).ok().filter(Value::is_object))
}

pub(super) fn unwrap(mut value: Value) -> Result<Value, &'static str> {
    for _ in 0..8 {
        if super::super::is_unknown_tool_response(&value) {
            return Err(super::super::LEGACY_TOOL_REQUIRED);
        }
        if value["isError"] == true || value["status"] == "failed" {
            return Err(tool_failure_code(&value));
        }
        if let Some(next) = ["structuredContent", "result", "response"]
            .iter()
            .find_map(|k| value.get(*k).filter(|v| v.is_object()))
        {
            value = next.clone();
            continue;
        }
        if let Some(text) = value.pointer("/content/0/text").and_then(Value::as_str)
            && value["content"].as_array().is_some_and(|v| v.len() == 1)
            && text.trim_start().starts_with('{')
        {
            value = serde_json::from_str(text).map_err(|_| "gptadmin_invalid_response")?;
            continue;
        }
        return Ok(value);
    }
    Err("gptadmin_invalid_response")
}
