use super::*;

pub(super) fn eligible_completion_candidate(row: &Value) -> bool {
    let fields = native_fields(row);
    let value = fields.as_ref();
    let source = value
        .get("text")
        .or_else(|| value.get("content"))
        .or_else(|| value.get("parts"))
        .unwrap_or(&Value::Null);
    !text(source).trim().is_empty()
        && value["partial"] != true
        && value["running_tool"] != true
        && value["error"].is_null()
        && value["info"]["error"].is_null()
        && value["endTurn"] != false
        && value["end_turn"] != false
        && value["recipient"]
            .as_str()
            .is_none_or(|recipient| recipient == "all")
        && value["tool_calls"].as_array().is_none_or(Vec::is_empty)
        && !matches!(
            value["finish"]
                .as_str()
                .or_else(|| value["info"]["finish"].as_str()),
            Some("tool-calls" | "tool_calls" | "error" | "length" | "content-filter")
        )
        && !matches!(
            value["completionStatus"]
                .as_str()
                .or_else(|| value["status"].as_str()),
            Some("in_progress" | "inProgress" | "failed" | "cancelled" | "aborted")
        )
        && !value["content"]
            .as_array()
            .or_else(|| value["parts"].as_array())
            .is_some_and(|parts| {
                parts.iter().any(|part| {
                    matches!(
                        part["type"].as_str(),
                        Some("tool" | "tool_use" | "tool_call")
                    ) && matches!(
                        part["state"]["status"].as_str(),
                        Some("running" | "streaming" | "pending")
                    )
                })
            })
}

pub fn message_observations(rows: &[Value]) -> Vec<ObservedMessage> {
    let mut result = Vec::new();
    for row in rows {
        if let Some(row) = observed_message(row, result.len()) {
            result.push(row);
        }
    }
    result
}

/// A normalized page. Finality is accepted only with native terminal evidence.
pub fn messages(rows: &[Value]) -> Vec<IndexedMessage> {
    message_observations(rows)
        .into_iter()
        .map(|row| row.message)
        .collect()
}
