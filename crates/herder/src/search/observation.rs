//! Pure projections of already observed native transcripts. No reader or clock lives here.
use super::messages::IndexedMessage;
use serde_json::{Value, json};
use std::borrow::Cow;

#[derive(Debug, Clone)]
pub struct ObservedMessage {
    pub message: IndexedMessage,
    /// False only when this normalized projection omitted completion evidence.
    pub finality_known: bool,
    /// A native ID was absent; the provisional position is safe only in a full source.
    pub positional_id: bool,
}

#[derive(Debug, Clone)]
pub struct TranscriptObservation {
    pub messages: Vec<ObservedMessage>,
    pub recognized: bool,
}

/// OpenCode turn reads are newest first. Only native timestamps prove a reorder;
/// an un-timestamped projection keeps its provider order unchanged.
pub fn chronological_observations(rows: &mut [ObservedMessage]) {
    if rows.iter().all(|row| row.message.timestamp_ms.is_some()) {
        rows.sort_by(|left, right| {
            left.message
                .timestamp_ms
                .cmp(&right.message.timestamp_ms)
                .then_with(|| left.message.message_id.cmp(&right.message.message_id))
        });
    }
}

fn native_fields(row: &Value) -> Cow<'_, Value> {
    let value = row.get("payload").unwrap_or(row);
    let Some(metadata) = value["_herder_index"].as_object() else {
        return Cow::Borrowed(value);
    };
    let mut value = value.clone();
    for key in ["phase", "completionStatus", "endTurn", "finished_at"] {
        if let Some(field) = metadata.get(key) {
            value[key] = field.clone();
        }
    }
    Cow::Owned(value)
}

/// Internal adapter evidence is consumed before presenting the unchanged legacy page.
pub fn public_page(mut page: Value) -> Value {
    if let Some(rows) = page["messages"].as_array_mut() {
        for row in rows {
            if let Some(row) = row.as_object_mut() {
                row.remove("_herder_index");
            }
        }
    }
    page
}

fn text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| {
                if part.is_string() {
                    part.as_str()
                } else if part["type"]
                    .as_str()
                    .is_none_or(|kind| matches!(kind, "text" | "input_text" | "output_text"))
                {
                    part["text"].as_str()
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => text(
            value
                .get("parts")
                .or_else(|| value.get("text"))
                .unwrap_or(&Value::Null),
        ),
        _ => String::new(),
    }
}

fn timestamp(value: &Value) -> Option<String> {
    if let Some(value) = value.as_str() {
        return chrono::DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|value| value.to_rfc3339());
    }
    let number = value.as_f64()?;
    if !number.is_finite() {
        return None;
    }
    let millis = if number.abs() < 100_000_000_000.0 {
        number * 1000.0
    } else {
        number
    };
    chrono::DateTime::from_timestamp_millis(millis as i64).map(|value| value.to_rfc3339())
}

fn message_time(value: &Value, row: &Value) -> Option<i64> {
    value["timestamp_ms"]
        .as_i64()
        .or_else(|| {
            timestamp(&value["timestamp"])
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                .map(|value| value.timestamp_millis())
        })
        .or_else(|| {
            value["time"]["created"]
                .as_f64()
                .or_else(|| value["info"]["time"]["created"].as_f64())
                .or_else(|| value["created"].as_f64())
                .filter(|value| value.is_finite())
                .map(|value| value as i64)
        })
        .or_else(|| {
            value["create_time"]
                .as_f64()
                .or_else(|| value["createdAt"].as_f64())
                .filter(|value| value.is_finite())
                .map(|value| (value * 1000.0) as i64)
        })
        .or_else(|| {
            timestamp(&row["timestamp"])
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                .map(|value| value.timestamp_millis())
        })
}

fn message(row: &Value, ordinal: usize) -> Option<IndexedMessage> {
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

fn observed_message(row: &Value, ordinal: usize) -> Option<ObservedMessage> {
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

fn eligible_completion_candidate(row: &Value) -> bool {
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

fn collect_document(value: &Value, rows: &mut Vec<Value>, recognized: &mut bool) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_turn_observations_use_native_creation_order_only_when_proven() {
        let rows = [
            json!({"id":"a2","role":"assistant","text":"latest","created":4000}),
            json!({"id":"u2","role":"user","text":"second","created":3000}),
            json!({"id":"a1","role":"assistant","text":"first answer","created":2000}),
            json!({"id":"u1","role":"user","text":"first","created":1000}),
        ];
        let mut observed = message_observations(&rows);
        chronological_observations(&mut observed);
        assert_eq!(
            observed
                .iter()
                .map(|row| row.message.message_id.as_str())
                .collect::<Vec<_>>(),
            ["u1", "a1", "u2", "a2"]
        );
        let mut unknown = message_observations(&[
            rows[0].clone(),
            json!({"id":"unknown","role":"user","text":"unknown"}),
        ]);
        chronological_observations(&mut unknown);
        assert_eq!(
            unknown
                .iter()
                .map(|row| row.message.message_id.as_str())
                .collect::<Vec<_>>(),
            ["a2", "unknown"]
        );
    }

    #[test]
    fn known_truncated_jsonl_retains_only_the_valid_prefix() {
        let source = b"{\"id\":\"a\",\"role\":\"user\",\"text\":\"prefix needle\"}\n{\"id\":\"b\",\"role\":\"assistant\",\"text\":\"unfinished";
        let partial = transcript_observation_with_truncation(source, true);
        assert!(partial.recognized);
        assert_eq!(partial.messages.len(), 1);
        assert_eq!(partial.messages[0].message.message_id, "a");
        assert_eq!(partial.messages[0].message.text, "prefix needle");
        let full = transcript_observation_with_truncation(source, false);
        assert!(!full.recognized);
        assert!(full.messages.is_empty());
        let corrupted = b"{\"id\":\"a\",\"role\":\"user\",\"text\":\"prefix\"}\nnot-json\n";
        assert!(!transcript_observation_with_truncation(corrupted, true).recognized);
        assert!(!transcript_observation_with_truncation(b"{\"id\":", true).recognized);
    }

    #[test]
    fn completed_chatgpt_without_channel_is_final_but_explicit_intermediate_is_not() {
        for (phase, expected) in [
            (None, true),
            (Some("final"), true),
            (Some("analysis"), false),
            (Some("commentary"), false),
        ] {
            for camel_case in [false, true] {
                let mut value = json!({"id":"answer","role":"assistant","text":"finished fixture"});
                if let Some(phase) = phase {
                    value["channel"] = json!(phase);
                }
                if camel_case {
                    value["completionStatus"] = json!("finished_successfully");
                    value["endTurn"] = json!(true);
                } else {
                    value["status"] = json!("finished_successfully");
                    value["end_turn"] = json!(true);
                }
                let result = message(&value, 0).unwrap();
                assert_eq!(
                    result.is_final, expected,
                    "phase={phase:?}, camel_case={camel_case}"
                );
                assert!(result.finished_at.is_none());
            }
        }
        for value in [
            json!({"id":"a","role":"assistant","text":"stream","completionStatus":"in_progress","endTurn":false}),
            json!({"id":"a","role":"assistant","text":"partial","completionStatus":"finished_successfully","endTurn":true,"partial":true}),
            json!({"id":"a","role":"assistant","text":"tool","completionStatus":"finished_successfully","endTurn":true,"running_tool":true}),
        ] {
            assert!(!message(&value, 0).unwrap().is_final);
        }
    }

    #[test]
    fn terminal_evidence_skips_intermediate_tool_and_streaming_rows() {
        let rows = json!([
            {"id":"a","role":"assistant","text":"working","phase":"commentary","completed":1700000000000_i64},
            {"id":"b","role":"assistant","text":"tool stage","finish":"tool-calls","time":{"completed":1700000000000_i64}},
            {"id":"c","role":"assistant","text":"done","phase":"stop","completed":1700000000000_i64},
            {"id":"d","role":"assistant","text":"still streaming","phase":"final","completionStatus":"in_progress","endTurn":false},
            {"id":"e","role":"assistant","text":"final","phase":"final","completionStatus":"finished_successfully","endTurn":true},
            {"id":"f","role":"tool","text":"tool output","index_final":true}
        ]);
        let found = messages(rows.as_array().unwrap());
        assert_eq!(
            found
                .iter()
                .filter(|m| m.is_final)
                .map(|m| m.message_id.as_str())
                .collect::<Vec<_>>(),
            ["c", "e"]
        );
        assert!(
            found[4].finished_at.is_none(),
            "creation time is not a finish timestamp"
        );
    }

    #[test]
    fn codex_final_requires_completed_turn_and_exact_final_phase() {
        let thread = json!({"turns":[
            {"id":"one","status":"completed","completedAt":1700000000,"items":[{"id":"u","type":"userMessage","content":[{"type":"text","text":"go"}]},{"id":"a","type":"agentMessage","phase":"commentary","text":"progress"},{"id":"f","type":"agentMessage","phase":"final_answer","text":"done"}]},
            {"id":"two","status":"inProgress","items":[{"id":"a","type":"agentMessage","phase":"final_answer","text":"partial"}]}
        ]});
        let rows = codex_turns(&thread);
        assert_eq!(rows.iter().filter(|m| m.is_final).count(), 1);
        assert_eq!(rows[2].message_id, "turn:one:f");
        assert!(rows[2].finished_at.is_some());
        assert!(!rows[3].is_final);
    }

    #[test]
    fn jsonl_deduplicates_mirrors_and_attaches_only_matching_completion() {
        let rows = [
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"go"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"working"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"done"}]}}),
            json!({"timestamp":"2026-12-10T12:00:00Z","type":"event_msg","payload":{"type":"task_complete"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","text":"later progress"}}),
        ];
        let bytes = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let rows = transcript(bytes.as_bytes());
        assert_eq!(rows.len(), 4);
        assert!(rows[2].is_final);
        assert_eq!(
            rows[2].finished_at.as_deref(),
            Some("2026-12-10T12:00:00+00:00")
        );
        assert!(!rows[3].is_final);
    }

    #[test]
    fn another_turn_or_failed_terminal_does_not_finalize_a_candidate() {
        for completion in [
            json!({"type":"task_complete","turn_id":"other"}),
            json!({"type":"task_complete","turn_id":"current","status":"failed"}),
            json!({"type":"turn_failed","turn_id":"current"}),
        ] {
            let rows = [
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"current"}}),
                json!({"type":"response_item","payload":{"role":"assistant","type":"message","phase":"final_answer","text":"candidate"}}),
                json!({"timestamp":"2026-12-10T12:00:00Z","type":"event_msg","payload":completion}),
            ];
            let bytes = rows
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!transcript(bytes.as_bytes())[0].is_final);
        }
    }

    #[test]
    fn known_empty_is_distinct_from_malformed_and_unsupported_source() {
        for source in [b"[]".as_slice(), br#"{"messages":[]}"#, br#"{"data":[]}"#] {
            let observed = transcript_observation(source);
            assert!(observed.recognized);
            assert!(observed.messages.is_empty());
        }
        for source in [
            b"{".as_slice(),
            b"plain text",
            br#"{"arbitrary":"metadata"}"#,
        ] {
            assert!(!transcript_observation(source).recognized);
        }
    }

    #[test]
    fn private_metadata_is_indexed_and_removed_from_public_message_pages() {
        let public = json!({"messages":[{"id":"a","role":"assistant","text":"done","timestamp":"2026-12-10T12:00:00Z"}],"next_cursor":null,"complete":false});
        let mut internal = public.clone();
        internal["messages"][0]["_herder_index"] =
            json!({"phase":"final","completionStatus":"finished_successfully","endTurn":true});
        let rows = message_observations(internal["messages"].as_array().unwrap());
        assert!(rows[0].message.is_final);
        assert!(rows[0].finality_known);
        assert_eq!(rows[0].message.timestamp_ms, Some(1796904000000));
        assert_eq!(public_page(internal), public);
    }

    #[test]
    fn terminal_event_cannot_promote_reasoning_partial_or_error_content() {
        for content in [
            json!({"role":"assistant","phase":"final_answer","content":[{"type":"reasoning","text":"internal thought"}]}),
            json!({"role":"assistant","phase":"final_answer","text":"partial","partial":true}),
            json!({"role":"assistant","phase":"final_answer","text":"errored","error":{"message":"failed"}}),
            json!({"role":"assistant","phase":"final_answer","text":"tool in progress","running_tool":true}),
            json!({"role":"assistant","phase":"final_answer","text":"tool recipient","recipient":"python"}),
            json!({"role":"assistant","phase":"final_answer","text":"unfinished","endTurn":false}),
            json!({"role":"assistant","phase":"final_answer","text":"tool stage","finish":"tool-calls"}),
        ] {
            let rows = [
                json!({"type":"response_item","payload":content}),
                json!({"type":"event_msg","payload":{"type":"task_complete"}}),
            ];
            let bytes = rows
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            let observed = transcript(bytes.as_bytes());
            assert_eq!(
                observed.len(),
                1,
                "intermediate text should remain searchable"
            );
            assert!(!observed[0].is_final);
        }
    }
}

#[cfg(test)]
#[path = "pr275_review_regressions.rs"]
mod pr275_review_regressions;
