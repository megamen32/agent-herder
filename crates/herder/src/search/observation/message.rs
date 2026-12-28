use super::*;

pub(super) fn message(row: &Value, ordinal: usize) -> Option<IndexedMessage> {
    let fields = native_fields(row);
    let value = fields.as_ref();
    let role = value["role"]
        .as_str()
        .or_else(|| value["author"]["role"].as_str())
        .or_else(|| value["info"]["role"].as_str())
        .or_else(|| value["type"].as_str())?;
    if !matches!(role, "user" | "assistant" | "tool" | "system") {
        return None;
    }
    let source = value
        .get("text")
        .or_else(|| value.get("content"))
        .or_else(|| value.get("parts"))
        .unwrap_or(&Value::Null);
    let mut body = text(source);
    let reasoning_only = body.is_empty();
    if reasoning_only {
        // Reasoning remains searchable when it is a separate native message,
        // but is never promoted into the final assistant answer.
        body = source
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| matches!(part["type"].as_str(), Some("reasoning" | "thinking")))
            .filter_map(|part| part["text"].as_str().or_else(|| part["thinking"].as_str()))
            .collect::<Vec<_>>()
            .join("\n");
        if role == "tool" && body.is_empty() {
            body = source
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|part| {
                    part["text"]
                        .as_str()
                        .or_else(|| part["content"].as_str())
                        .or_else(|| part["output"].as_str())
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
    }
    if body.is_empty() {
        return None;
    }
    let id = value["id"]
        .as_str()
        .or_else(|| value["info"]["id"].as_str())
        .filter(|id| !id.is_empty());
    let message_id = match (id, value["turn_id"].as_str()) {
        (Some(id), Some(turn)) => format!("turn:{turn}:{id}"),
        (Some(id), None) => id.to_owned(),
        _ => format!("position:{}", ordinal + 1),
    };
    let phase = value["phase"]
        .as_str()
        .or_else(|| value["channel"].as_str());
    let finished_at = ["finished_at", "completedAt", "completed"]
        .iter()
        .find_map(|key| timestamp(&value[*key]))
        .or_else(|| timestamp(&value["time"]["completed"]))
        .or_else(|| timestamp(&value["info"]["time"]["completed"]));
    let finish = value["finish"]
        .as_str()
        .or_else(|| value["info"]["finish"].as_str());
    let running_tool = value["running_tool"] == true
        || value["content"]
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
            });
    let explicit_final = value["index_final"] == true
        || (phase == Some("stop") && finished_at.is_some())
        || (finish == Some("stop") && finished_at.is_some())
        || (matches!(phase, None | Some("final"))
            && value["completionStatus"] == "finished_successfully"
            && value["endTurn"] == true)
        || (matches!(phase, None | Some("final"))
            && value["status"] == "finished_successfully"
            && value["end_turn"] == true);
    let is_final = role == "assistant"
        && explicit_final
        && !reasoning_only
        && value["partial"] != true
        && !running_tool
        && value["error"].is_null()
        && value["info"]["error"].is_null()
        && value["delivery"] != "async"
        && !matches!(phase, Some("analysis" | "commentary"))
        && eligible_completion_candidate(row);
    Some(IndexedMessage {
        message_id,
        message_no: (ordinal + 1) as u64,
        role: role.to_owned(),
        text: body,
        finished_at,
        timestamp_ms: message_time(value, row),
        is_final,
    })
}

pub(super) fn observed_message(row: &Value, ordinal: usize) -> Option<ObservedMessage> {
    let message = message(row, ordinal)?;
    let fields = native_fields(row);
    let value = fields.as_ref();
    let phase = value["phase"]
        .as_str()
        .or_else(|| value["channel"].as_str());
    let finality_known = [
        "index_final",
        "completionStatus",
        "endTurn",
        "end_turn",
        "finish",
        "partial",
        "error",
    ]
    .iter()
    .any(|key| value.get(*key).is_some_and(|v| !v.is_null()))
        || matches!(phase, Some("stop" | "commentary" | "analysis"))
        || value["status"].as_str().is_some_and(|v| {
            matches!(
                v,
                "in_progress" | "finished_successfully" | "failed" | "cancelled"
            )
        })
        || !value["info"]["finish"].is_null()
        || !value["info"]["error"].is_null()
        || value["running_tool"] == true
        || value["delivery"] == "async"
        || value["recipient"]
            .as_str()
            .is_some_and(|recipient| recipient != "all")
        || value["tool_calls"]
            .as_array()
            .is_some_and(|calls| !calls.is_empty())
        || value["content"]
            .as_array()
            .or_else(|| value["parts"].as_array())
            .is_some_and(|parts| {
                parts.iter().any(|part| {
                    matches!(
                        part["type"].as_str(),
                        Some("reasoning" | "thinking" | "tool" | "tool_use" | "tool_call")
                    )
                })
            });
    let positional_id = value["id"]
        .as_str()
        .or_else(|| value["info"]["id"].as_str())
        .is_none_or(str::is_empty);
    Some(ObservedMessage {
        message,
        finality_known,
        positional_id,
    })
}
