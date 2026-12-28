use super::*;

/// Turn summaries already read by Codex receipt/completion paths. The returned
/// records are sparse; their native IDs must be joined to ordinary message rows.
pub fn codex_turns(thread: &Value) -> Vec<IndexedMessage> {
    let mut rows = Vec::new();
    for turn in thread["turns"].as_array().into_iter().flatten() {
        let terminal = turn["status"] == "completed" && turn["error"].is_null();
        for item in turn["items"].as_array().into_iter().flatten() {
            let role = match item["type"].as_str() {
                Some("userMessage") => "user",
                Some("agentMessage") => "assistant",
                _ => continue,
            };
            let mut row = item.clone();
            row["role"] = json!(role);
            row["turn_id"] = turn["id"].clone();
            row["index_final"] =
                json!(terminal && item["phase"] == "final_answer" && item["delivery"] != "async");
            row["completedAt"] = turn["completedAt"].clone();
            rows.push(row);
        }
    }
    messages(&rows)
}

pub(super) fn collect_document(value: &Value, rows: &mut Vec<Value>, recognized: &mut bool) {
    if let Some(values) = value.as_array() {
        *recognized |= values.is_empty();
        for value in values {
            collect_document(value, rows, recognized);
        }
    } else if let Some(values) = value["messages"]
        .as_array()
        .or_else(|| value["data"].as_array())
    {
        *recognized |= values.is_empty();
        for value in values {
            collect_document(value, rows, recognized);
        }
    } else if value["mapping"].is_object() {
        *recognized = true;
        // Only the active conversation branch, in native parent order.
        let mapping = &value["mapping"];
        let mut current = value["current_node"].as_str();
        let mut seen = std::collections::BTreeSet::new();
        let mut branch = Vec::new();
        while let Some(id) = current.filter(|id| seen.insert((*id).to_owned())) {
            let node = &mapping[id];
            if node["message"].is_object() {
                branch.push(node["message"].clone());
            }
            current = node["parent"].as_str();
        }
        rows.extend(branch.into_iter().rev());
    } else {
        *recognized |= value["type"] == "session_meta" || message(value, 0).is_some();
        rows.push(value.clone());
    }
}

/// Decode an observed complete/partial JSON or JSONL source. A source without
/// recognizable messages produces no invented text or completion record.
pub fn transcript(bytes: &[u8]) -> Vec<IndexedMessage> {
    transcript_observation(bytes)
        .messages
        .into_iter()
        .map(|row| row.message)
        .collect()
}

pub fn transcript_observation(bytes: &[u8]) -> TranscriptObservation {
    transcript_observation_with_truncation(bytes, false)
}

/// A known byte-limited JSONL source may retain complete records before an
/// unfinished final record. Syntax errors in a full source never authorize a
/// replacement, and an arbitrary malformed middle record is not a cutoff.
pub fn transcript_observation_with_truncation(
    bytes: &[u8],
    truncated: bool,
) -> TranscriptObservation {
    let mut rows = Vec::new();
    let mut recognized = false;
    for value in serde_json::Deserializer::from_slice(bytes).into_iter::<Value>() {
        match value {
            Ok(value) => collect_document(&value, &mut rows, &mut recognized),
            Err(error) if truncated && error.is_eof() && recognized => break,
            Err(_) => {
                return TranscriptObservation {
                    messages: Vec::new(),
                    recognized: false,
                };
            }
        }
    }
    let mut result: Vec<ObservedMessage> = Vec::new();
    let mut candidate: Option<(usize, Option<String>)> = None;
    let mut active_turn: Option<String> = None;
    for row in &rows {
        let payload = row.get("payload").unwrap_or(row);
        let kind = payload["type"].as_str().unwrap_or("");
        let turn_id = payload["turn_id"]
            .as_str()
            .or_else(|| payload["turnId"].as_str())
            .map(str::to_owned);
        if matches!(kind, "task_started" | "turn_started") {
            candidate = None;
            active_turn = turn_id.clone();
        }
        if kind == "user_message" {
            candidate = None;
        }
        if matches!(kind, "task_complete" | "turn_completed") {
            let successful = payload["error"].is_null()
                && !matches!(
                    payload["status"].as_str(),
                    Some("failed" | "aborted" | "cancelled" | "interrupted")
                );
            if let Some((index, expected)) = candidate.as_ref() {
                let same_turn = match (expected.as_deref(), turn_id.as_deref()) {
                    (Some(expected), Some(actual)) => expected == actual,
                    (None, None) => active_turn.is_none(),
                    _ => false,
                };
                if same_turn {
                    let observed = &mut result[*index];
                    observed.message.is_final = successful;
                    observed.finality_known = true;
                    observed.message.finished_at = successful
                        .then(|| {
                            timestamp(&row["timestamp"])
                                .or_else(|| timestamp(&payload["completedAt"]))
                        })
                        .flatten();
                    candidate = None;
                    active_turn = None;
                }
            }
            continue;
        }
        if matches!(kind, "turn_aborted" | "task_failed" | "turn_failed") {
            if let Some((index, expected)) = candidate.as_ref()
                && expected.as_deref() == turn_id.as_deref()
            {
                result[*index].message.is_final = false;
                result[*index].message.finished_at = None;
                result[*index].finality_known = true;
                candidate = None;
                active_turn = None;
            }
            continue;
        }
        // event_msg mirrors response_item user/assistant messages in Codex JSONL.
        if matches!(kind, "user_message" | "agent_message") {
            continue;
        }
        if let Some(message) = observed_message(row, result.len()) {
            if message.message.role == "user" {
                candidate = None;
            }
            if message.message.role == "assistant"
                && matches!(
                    payload["phase"]
                        .as_str()
                        .or_else(|| payload["channel"].as_str()),
                    Some("final" | "final_answer")
                )
                && payload["delivery"] != "async"
                && eligible_completion_candidate(row)
            {
                candidate = Some((result.len(), turn_id.or_else(|| active_turn.clone())));
            }
            result.push(message);
        }
    }
    TranscriptObservation {
        messages: result,
        recognized,
    }
}
