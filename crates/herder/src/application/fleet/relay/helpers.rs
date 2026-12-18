use super::*;

pub(super) fn is_event_stream(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"))
}

pub(super) fn instruction_context(value: &Value) -> Result<&str, &'static str> {
    value
        .get("context")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .pointer("/instructions/context")
                .and_then(Value::as_str)
        })
        .ok_or("gptadmin_instruction_context_missing")
}

pub(super) fn exec_arguments(code: String, context: String) -> Value {
    json!({"code":code,"timeout_ms":30000,"max_output_bytes":65536,"context":context})
}

pub(super) fn unwrap(mut value: Value) -> Result<Value, &'static str> {
    for _ in 0..8 {
        if super::super::is_unknown_tool_response(&value) {
            return Err(super::super::LEGACY_TOOL_REQUIRED);
        }
        if value["isError"] == true || value["status"] == "failed" {
            return Err("gptadmin_tool_failed");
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
