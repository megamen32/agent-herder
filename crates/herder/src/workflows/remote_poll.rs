use super::*;

/// How often a step on another instance is polled for its answer.
pub(crate) const REMOTE_POLL_MS: u64 = 5_000;

pub const WORKFLOW_TURN_CURSOR: &str = "workflow-turn";

pub(crate) async fn read_remote_workflow_messages<F>(
    read: impl Fn(catalog::Request) -> F,
    session_ref: &str,
    cursor: String,
) -> Value
where
    F: Future<Output = Value>,
{
    let request = |cursor| {
        catalog::Request::Session(catalog::Session::Messages {
            session_ref: session_ref.to_owned(),
            cursor,
        })
    };
    let messages = read(request(Some(cursor))).await;
    if messages["code"] == "unsupported_cursor" {
        read(request(None)).await
    } else {
        messages
    }
}

/// The answer of a child session on another instance, read from the generic
/// `session status` and `session messages` results.
pub(crate) fn remote_answer(
    status: &Value,
    messages: &Value,
    last_message_id: Option<&str>,
    turn_id: Option<&str>,
) -> Result<Option<WorkflowCompletion>, String> {
    let (mut status, mut messages) = (status.clone(), messages.clone());
    let normalized = remote_opencode::normalize(&mut status, &mut messages, turn_id);
    if let Some(failure) = status.get("failure").filter(|failure| !failure.is_null()) {
        return Err(failure
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| failure.to_string()));
    }
    let state = status["status"].as_str().unwrap_or_default();
    if matches!(state, "failed" | "error" | "systemError") {
        return Err(format!("child session reported {state}"));
    }
    // A browser chat has no `event`: its own stream reports `turn` (ended, or ended by a guess) next to `idle`.
    let chat_turn_ended = matches!(status["turn"].as_str(), Some("ended" | "ended_guess"));
    if !(matches!(state, "completed" | "finished")
        || state == "idle" && (status["event"] == "completed" || chat_turn_ended))
    {
        return Ok(None);
    }
    let list = messages["page"]["messages"]
        .as_array()
        .or_else(|| messages["messages"].as_array());
    let Some(list) = list else {
        return Ok(None);
    };
    let Some(last_user_index) = list
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| (message["role"] == "user").then_some(index))
    else {
        if messages["page"]["complete"] == false || messages["complete"] == false {
            return Err(
                "completed child turn has no user prompt in the incomplete message page".into(),
            );
        }
        return Ok(None);
    };
    let Some(message) = list.iter().skip(last_user_index + 1).rev().find(|message| {
        normalized || message["role"] != "assistant"
            || message["text"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
    }) else {
        return Ok(None);
    };
    let text = message["text"].as_str().unwrap_or_default().trim();
    if let Some(turn_id) = turn_id
        && let Some(message_turn) = message["turn_id"]
            .as_str()
            .or_else(|| message["turnId"].as_str())
        && message_turn != turn_id
    {
        return Ok(None);
    }
    if text.is_empty()
        || message["role"] != "assistant"
        || matches!(
            message["phase"].as_str(),
            Some("commentary" | "partial_answer")
        )
        || message["partial"] == true
        || (message.get("partial").is_some() && message["phase"] != "stop")
        || message["delivery"] == "async"
        || message["questions"]
            .as_array()
            .is_some_and(|questions| !questions.is_empty())
        || is_question(text)
    {
        return Ok(None);
    }
    let id = ["id", "message_id", "messageId", "nativeMessageId"]
        .iter()
        .find_map(|key| message[*key].as_str());
    Ok(id.and_then(|id| take_unseen_completion(last_message_id, id, Some(text.to_owned()))))
}

pub(crate) fn remote_last_assistant(messages: &Value) -> Option<&str> {
    messages["page"]["messages"]
        .as_array()
        .or_else(|| messages["messages"].as_array())?
        .iter()
        .rev()
        .find_map(|message| {
            (message["role"] == "assistant")
                .then(|| message["text"].as_str())
                .flatten()
        })
}

/// A delivery whose outcome is still being confirmed, or whose key was
/// already used, may have reached the child: treat it as sent and read the
/// answer, instead of prompting the child again with the same request.
pub(crate) fn delivery_may_have_landed(result: &CallToolResult) -> bool {
    result.structured_content.as_ref().is_some_and(|content| {
        content["effect"] == "unknown"
            || matches!(
                content["code"].as_str(),
                Some("outcome_unknown" | "idempotency_conflict")
            )
    })
}

pub(crate) fn native_delivery_id(result: &CallToolResult) -> Option<&str> {
    result.structured_content.as_ref()?["native_receipt_id"]
        .as_str()
        .filter(|id| !id.is_empty() && !id.starts_with("queued:"))
}

pub(crate) fn delivery_requires_receipt(result: &CallToolResult) -> bool {
    delivery_may_have_landed(result)
        || result
            .structured_content
            .as_ref()
            .is_some_and(|content| !content["_herder_delivery_task"].is_null())
}

#[cfg(test)]
mod chatgpt_turn_tests {
    use super::*;
    use serde_json::json;

    fn page() -> Value {
        json!({"page": {"messages": [
            {"role": "user", "id": "prompt", "text": "prompt"},
            {"role": "assistant", "id": "answer-1", "text": "Москва, Париж, Токио.\n\nШАГ 1 ГОТОВ"},
        ]}})
    }

    #[test]
    fn table_a_chatgpt_status_without_an_event_completes_the_ask_when_its_turn_ended() {
        // A ChatGPT chat reports `turn` (its own stream's signal), never the codex `event`.
        let done = || Ok(Some(WorkflowCompletion { message_id: "answer-1".into(), text: "Москва, Париж, Токио.\n\nШАГ 1 ГОТОВ".into() }));
        for (status, expected) in [
            (json!({"status": "idle", "turn": "ended"}), done()),
            (json!({"status": "idle", "turn": "ended_guess"}), done()),
            (json!({"status": "idle", "turn": "running"}), Ok(None)),
            (json!({"status": "running", "turn": "ended"}), Ok(None)),
            (json!({"status": "unknown", "turn": "ended"}), Ok(None)),
            (json!({"status": "idle"}), Ok(None)),
            (json!({"status": "idle", "event": "completed"}), done()),
        ] {
            assert_eq!(remote_answer(&status, &page(), None, None), expected, "{status}");
        }
    }
}
