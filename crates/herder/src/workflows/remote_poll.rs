use super::*;

/// How often a step on another instance is polled for its answer.
pub(crate) const REMOTE_POLL_MS: u64 = 5_000;
const REMOTE_POLL_MAX_MS: u64 = 30_000;

pub(crate) fn remote_poll_pause_ms(previous_ms: u64, activity_changed: bool) -> u64 {
    if activity_changed || previous_ms < REMOTE_POLL_MS {
        REMOTE_POLL_MS
    } else {
        previous_ms.saturating_mul(2).min(REMOTE_POLL_MAX_MS)
    }
}

pub const WORKFLOW_TURN_CURSOR: &str = "workflow-turn";

pub(crate) async fn read_remote_workflow_messages<F>(
    read: impl Fn(catalog::Request) -> F,
    session_ref: &str,
    cursor: String,
    cursor_supported: bool,
) -> (Value, bool)
where
    F: Future<Output = Value>,
{
    let request = |cursor| {
        catalog::Request::Session(catalog::Session::Messages {
            session_ref: session_ref.to_owned(),
            cursor,
            last: None,
        })
    };
    if !cursor_supported {
        return (read(request(None)).await, false);
    }
    let messages = read(request(Some(cursor))).await;
    if messages["code"] == "unsupported_cursor" {
        (read(request(None)).await, true)
    } else {
        (messages, false)
    }
}

#[cfg(test)]
mod polling_cost_tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn silent_remote_ask_backs_off_and_resets_when_activity_changes() {
        assert_eq!(remote_poll_pause_ms(0, false), 5_000);
        assert_eq!(remote_poll_pause_ms(5_000, false), 10_000);
        assert_eq!(remote_poll_pause_ms(10_000, false), 20_000);
        assert_eq!(remote_poll_pause_ms(20_000, false), 30_000);
        assert_eq!(remote_poll_pause_ms(30_000, false), 30_000);
        assert_eq!(remote_poll_pause_ms(30_000, true), 5_000);
    }

    #[tokio::test]
    async fn silent_ask_does_not_repeat_refused_cursor_and_caps_answer_latency() {
        let cursors = Mutex::new(Vec::new());
        let read = |request| {
            let catalog::Request::Session(catalog::Session::Messages { cursor, .. }) = request else {
                unreachable!()
            };
            cursors.lock().unwrap().push(cursor.clone());
            std::future::ready(if cursor.is_some() {
                json!({"code":"unsupported_cursor"})
            } else {
                json!({"messages":[]})
            })
        };
        let mut now = 0;
        let mut pause = 0;
        let mut cursor_supported = true;
        let mut polls = Vec::new();
        while now < 60_000 {
            polls.push(now);
            let (_, refused) = read_remote_workflow_messages(
                &read,
                "child",
                "workflow-turn:ask".into(),
                cursor_supported,
            )
            .await;
            cursor_supported &= !refused;
            pause = remote_poll_pause_ms(pause, false);
            now += pause;
        }
        let cursors = cursors.into_inner().unwrap();
        assert_eq!(cursors.len(), 5, "four polls, with only one refused cursor attempt");
        assert_eq!(cursors.iter().filter(|cursor| cursor.is_some()).count(), 1);
        assert_eq!(polls, [0, 5_000, 15_000, 35_000]);
        assert!(polls.windows(2).all(|pair| pair[1] - pair[0] <= REMOTE_POLL_MAX_MS));
    }
}

/// The answer of a child session on another instance, read from the generic
/// `session status` and `session messages` results.
pub fn remote_answer(
    status: &Value,
    messages: &Value,
    last_message_id: Option<&str>,
    turn_id: Option<&str>,
) -> Result<Option<WorkflowCompletion>, String> {
    remote_answer_bound(status, messages, last_message_id, turn_id, None)
}

/// A page-observed prompt is not a native receipt. Its answer must have the
/// exact user-message window and its own final-message evidence.
pub(super) fn remote_observed_answer(
    status: &Value,
    messages: &Value,
    last_message_id: Option<&str>,
    prompt_id: &str,
) -> Result<Option<WorkflowCompletion>, String> {
    remote_answer_bound(status, messages, last_message_id, None, Some(prompt_id))
}

fn remote_answer_bound(
    status: &Value,
    messages: &Value,
    last_message_id: Option<&str>,
    turn_id: Option<&str>,
    observed_prompt: Option<&str>,
) -> Result<Option<WorkflowCompletion>, String> {
    let (mut status, mut messages) = (status.clone(), messages.clone());
    let normalized = observed_prompt.is_none() && remote_opencode::normalize(&mut status, &mut messages, turn_id);
    if let Some(failure) = status.get("failure").filter(|failure| !failure.is_null()) {
        if observed_prompt.is_some() { return Ok(None); }
        return Err(failure
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| failure.to_string()));
    }
    let state = status["status"].as_str().unwrap_or_default();
    if state == "stopped" { return Err("child turn stopped".into()); }
    if matches!(state, "failed" | "error" | "systemError") {
        if observed_prompt.is_some() { return Ok(None); }
        return Err(format!("child session reported {state}"));
    }
    // A browser chat has no `event`: its own stream reports `turn` (ended, or ended by a guess) next to `idle`.
    let chat_turn_ended = matches!(status["turn"].as_str(), Some("ended" | "ended_guess"))
        // An OpenCode session says that its turn finished with `finishedAt` (and `complete`), not with an event.
        || status["complete"] == true && status["finishedAt"].as_str().is_some_and(|at| !at.is_empty());
    // A chat with no tab of ours has no stream and no status; its reply, read through a short-lived tab, must
    // itself say that it ended (see the check on the reply below).
    let unmounted = state == "unknown" && status["cacheMiss"] == "no_mounted_tab";
    // Any other idle or running child answers only by a reply to this very prompt that says itself that it ended: a
    // claude.ai session stays `running` while its container lives.
    let by_mark = !(matches!(state, "completed" | "finished")
        || state == "idle" && (status["event"] == "completed" || chat_turn_ended)
        || unmounted);
    if by_mark && (normalized || !matches!(state, "idle" | "running")) {
        return Ok(None);
    }
    let list = messages["page"]["messages"]
        .as_array()
        .or_else(|| messages["messages"].as_array());
    let Some(list) = list else {
        return Ok(None);
    };
    if normalized && list.is_empty() || by_mark && observed_prompt.is_none() && prompt_window(list, turn_id).is_none() {
        return Ok(None);
    }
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
    // The answer is the reply to the prompt this ask sent (its receipt names the prompt message), not the reply to
    // whatever user message the chat has last: a test delivery or a second ask into the same role chat must not
    // be taken for the answer.
    let window = if normalized {
        Some((0, list.len()))
    } else if let Some(id) = observed_prompt {
        let Some(window) = observed_window(list, id) else { return Ok(None); };
        Some(window)
    } else {
        prompt_window(list, turn_id)
    };
    // A chat page may show an old copy of the chat: without the prompt on it, the last answer is to an older prompt.
    let needs_evidence = by_mark || observed_prompt.is_some() || unmounted || status["turn_at_ms"].is_u64();
    if needs_evidence && window.is_none() && turn_id.and_then(receipt_message_id).is_some() {
        return Ok(None);
    }
    let (last_user_index, end) = window.unwrap_or((last_user_index, list.len()));
    // Only a stop at the end of this prompt's window can supply an empty answer.
    let Some(message) = list.iter().take(end).skip(last_user_index + 1).rev().enumerate().find_map(|(index, message)| {
        if normalized {
            return (message["role"] == "assistant").then_some(message);
        }
        (message["role"] != "assistant"
            || (index == 0 && message["phase"] == "stop")
            || message["text"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())).then_some(message)
    }) else {
        return Ok(None);
    };
    // A turn that ended with a provider error answers the ask with that error: a later answer belongs to another turn.
    if !message["terminal_failure"].is_null() {
        return Err(format!("OpenCode turn reported an error: {}", message["terminal_failure"]));
    }
    if message["endTurn"] == true && message["completionStatus"] == "failed" && observed_prompt.is_none() {
        return Err(format!("child turn ended with an error: {}", message["text"].as_str().unwrap_or_default().trim()));
    }
    // The end of the stream says the turn ended, not that the text read from a page that may lag is the whole answer: a
    // reply of a chat with no tab, or of a status that carries the time of its stream's end, must say itself that it ended.
    let text = message["text"].as_str().unwrap_or_default().trim();
    if let Some(turn_id) = turn_id
        && let Some(message_turn) = message["turn_id"]
            .as_str()
            .or_else(|| message["turnId"].as_str())
        && message_turn != turn_id
    {
        return Ok(None);
    }
    let reply_ended = message["endTurn"] == true && message["completionStatus"] == "finished_successfully"
        || message["id"].as_str().is_some_and(|id| {
            messages["page"]["ended_message_ids"].as_array().is_some_and(|ids| ids.iter().any(|ended| ended == id))
        });
    if normalized && (state != "idle" || message["phase"] != "stop" || message["completed"].is_null()
        || list.iter().any(|row| row["running_tool"] == true))
        || (text.is_empty() && message["phase"] != "stop")
        || needs_evidence && !reply_ended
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

/// Pure: the message id the receipt (`ahap-receipt:v1:{"kind":"message","native_id":…}`) names.
pub(crate) fn receipt_message_id(turn_id: &str) -> Option<String> {
    let body: Value = serde_json::from_str(turn_id.strip_prefix("ahap-receipt:v1:")?).ok()?;
    (body["kind"] == "message").then(|| body["native_id"].as_str().map(str::to_owned)).flatten()
}

/// Native OpenCode readers can receive either a bare id or a message receipt.
pub fn opencode_prompt_id(turn: &str) -> String {
    receipt_message_id(turn).unwrap_or_else(|| turn.to_owned())
}

/// Count chronological rows after the prompt. Mail joins the work until the turn finishes.
pub fn opencode_turn_len(rows: impl Iterator<Item = (bool, bool)>) -> usize {
    let mut finished = false;
    rows.take_while(|&(user, row_finished)| {
        let belongs = !user || !finished;
        finished |= row_finished;
        belongs
    }).count()
}

#[test]
fn mail_only_starts_a_new_turn_after_stop() {
    for (rows, expected) in [("auas", 4), ("sus", 1), ("auaus", 5), ("aua", 3)] {
        let flags = rows.bytes().map(|r| (r == b'u', r == b's'));
        assert_eq!(opencode_turn_len(flags), expected, "{rows}");
    }
}

/// Pure: `(index of the prompt, end of its turn)` in the page when the receipt names a user message that is in it;
/// the turn ends where the next user message starts.
pub(crate) fn prompt_window(list: &[Value], turn_id: Option<&str>) -> Option<(usize, usize)> {
    let wanted = receipt_message_id(turn_id?)?;
    let id_of = |message: &Value| ["id", "nativeMessageId", "messageId", "message_id"].iter().find_map(|key| message[*key].as_str().map(str::to_owned));
    let prompt = list.iter().position(|message| message["role"] == "user" && id_of(message).as_deref() == Some(wanted.as_str()))?;
    let end = list.iter().skip(prompt + 1).position(|message| message["role"] == "user").map_or(list.len(), |next| prompt + 1 + next);
    Some((prompt, end))
}

// For an observational binding, do not take the first of duplicate or
// conflicting message identities, or fall back to the latest user message.
fn observed_window(list: &[Value], wanted: &str) -> Option<(usize, usize)> {
    let mut matches = list.iter().enumerate().filter(|(_, row)| {
        ["id","nativeMessageId","messageId","message_id"].iter().any(|key| row[*key] == wanted)
    });
    let (index, row) = matches.next()?;
    if matches.next().is_some() || row["role"] != "user"
        || ["id","nativeMessageId","messageId","message_id"].iter().any(|key|
            row.get(*key).is_some_and(|id| id.as_str() != Some(wanted))) {
        return None;
    }
    let end = list.iter().skip(index + 1).position(|message| message["role"] == "user")
        .map_or(list.len(), |next| index + 1 + next);
    Some((index,end))
}

/// Pure: the reply to the prompt this ask sent, as far as the page shows it. With a receipt that names a message, only
/// the assistant messages of THAT prompt's turn count: a page that does not show the prompt yet (a stale cache) shows
/// only older turns, and the last assistant message of the chat is then somebody else's answer. Without such a receipt
/// the last assistant message of the chat, as before.
pub(crate) fn reply_for_ask(messages: &Value, turn_id: Option<&str>) -> Option<String> {
    let mut messages = messages.clone();
    if remote_opencode::normalize(&mut Value::Null, &mut messages, turn_id) {
        return messages["page"]["messages"].as_array()?.iter().rev()
            .find(|row| row["role"] == "assistant")?["text"].as_str()
            .map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
    }
    if turn_id.and_then(receipt_message_id).is_none() {
        return remote_last_assistant(&messages).map(str::to_owned);
    }
    let list = messages["page"]["messages"].as_array().or_else(|| messages["messages"].as_array())?;
    let (prompt, end) = prompt_window(list, turn_id)?;
    list[prompt + 1..end]
        .iter()
        .rev()
        .filter(|message| message["role"] == "assistant" && message["phase"] != "commentary")
        .find_map(|message| message["text"].as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned))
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
            || crate::error::admitted_turn_failure(content)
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

    fn receipt(id: &str) -> String {
        format!("ahap-receipt:v1:{}", json!({"kind": "message", "native_id": id}))
    }

    #[test]
    fn table_the_answer_is_the_reply_to_the_prompt_the_ask_sent_not_to_the_last_user_message() {
        let chat = json!({"page": {"messages": [
            {"role": "user", "id": "ask", "text": "extract the goal"},
            {"role": "assistant", "id": "answer", "text": "the goal is X"},
            {"role": "user", "id": "test", "text": "a delivery test"},
            {"role": "assistant", "id": "other", "text": "принято"},
        ]}});
        let idle = json!({"status": "idle", "turn": "ended"});
        let completion = |id: &str, text: &str| Ok(Some(WorkflowCompletion { message_id: id.into(), text: text.into() }));
        for (turn, expected) in [
            (Some(receipt("ask")), completion("answer", "the goal is X")),
            (Some(receipt("test")), completion("other", "принято")),
            // A receipt of a message the page does not show (older than the page): the last turn, as before.
            (Some(receipt("missing")), completion("other", "принято")),
            (None, completion("other", "принято")),
        ] {
            assert_eq!(remote_answer(&idle, &chat, None, turn.as_deref()), expected, "{turn:?}");
        }
        // The prompt without a reply yet: nothing, even though a later turn has one.
        let waiting = json!({"page": {"messages": [
            {"role": "user", "id": "ask", "text": "extract the goal"},
            {"role": "user", "id": "test", "text": "a delivery test"},
            {"role": "assistant", "id": "other", "text": "принято"},
        ]}});
        assert_eq!(remote_answer(&idle, &waiting, None, Some(&receipt("ask"))), Ok(None));
    }

    /// Stand run 23.12: the leader's page still showed its old copy, so its answer to an older prompt was taken for the
    /// verdict and the run stopped.
    #[test]
    fn a_chat_that_does_not_show_the_prompt_of_the_ask_yet_has_no_answer_to_it() {
        let old = json!({"page": {"messages": [
            {"role": "user", "id": "role", "text": "Роль leader. Ответь: ГОТОВ"},
            {"role": "assistant", "id": "old", "text": "ГОТОВ", "endTurn": true, "completionStatus": "finished_successfully"},
        ]}});
        for status in [
            json!({"status": "idle", "turn": "ended", "turn_at_ms": 9_000}),
            json!({"status": "unknown", "cacheMiss": "no_mounted_tab"}),
        ] {
            assert_eq!(remote_answer(&status, &old, None, Some(&receipt("ask"))), Ok(None), "{status}");
            assert!(remote_answer(&status, &old, None, Some(&receipt("role"))).unwrap().is_some(), "{status}: its own prompt");
        }
    }

    #[test]
    fn table_an_unmounted_chat_is_answered_by_its_finished_reply_not_by_a_status_it_cannot_have() {
        // A role chat with no tab of ours has no stream to report `turn`: its status is `unknown` with
        // `cacheMiss: no_mounted_tab`. The reply read through a short-lived tab says itself that it ended.
        let reply = |extra: Value| {
            let mut reply = json!({"role": "assistant", "id": "answer-1", "text": "Цель: X"});
            reply.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            json!({"page": {"messages": [{"role": "user", "id": "prompt", "text": "prompt"}, reply]}})
        };
        let finished = json!({"completionStatus": "finished_successfully", "endTurn": true});
        let done = || Ok(Some(WorkflowCompletion { message_id: "answer-1".into(), text: "Цель: X".into() }));
        let unmounted = json!({"status": "unknown", "cacheMiss": "no_mounted_tab"});
        for (status, messages, expected) in [
            (unmounted.clone(), reply(finished.clone()), done()),
            (unmounted.clone(), reply(json!({})), Ok(None)),
            (unmounted.clone(), json!({"page": {"messages": [{"role": "user", "id": "prompt", "text": "prompt"}, {"role": "assistant", "id": "answer-1", "text": "Цель: X"}], "ended_message_ids": ["answer-1"]}}), done()),
            (unmounted.clone(), json!({"page": {"messages": [{"role": "user", "id": "prompt", "text": "prompt"}, {"role": "assistant", "id": "answer-1", "text": "Цель: X"}], "ended_message_ids": ["other"]}}), Ok(None)),
            (unmounted.clone(), reply(json!({"endTurn": true})), Ok(None)),
            (unmounted.clone(), reply(json!({"completionStatus": "in_progress", "endTurn": true})), Ok(None)),
            (unmounted.clone(), reply(json!({"completionStatus": "finished_successfully", "endTurn": false})), Ok(None)),
            // Not a missing tab: an unknown status stays unknown.
            (json!({"status": "unknown"}), reply(finished.clone()), Ok(None)),
            (json!({"status": "running", "cacheMiss": "no_mounted_tab"}), reply(finished), Ok(None)),
        ] {
            assert_eq!(remote_answer(&status, &messages, None, None), expected, "{status} {messages}");
        }
    }

    /// The real answers of the runner for a leader chat with no tab (recorded 22.12, see tests/fixtures/chatgpt-runner):
    /// the ask is answered by the reply the owner's evidence names, and the leader's strict review reads its verdict
    /// even though the conversation data wrapped the JSON in `<escape>`.
    #[test]
    fn the_recorded_leader_answers_reach_the_review_verdict() {
        use crate::adapters::chatgpt::autopilot_review::{Verdict, parse_verdict};
        let load = |text: &str| -> Value { serde_json::from_str::<Value>(text).unwrap()["result"].clone() };
        let status = load(include_str!("../../tests/fixtures/chatgpt-runner/leader_escape.session_status.json"));
        assert_eq!(status["cacheMiss"], "no_mounted_tab");
        for (fixture, expected) in [
            (include_str!("../../tests/fixtures/chatgpt-runner/leader_escape.session_messages.json"), Verdict::Continue("Выполни только шаг 2: назови три реки. Не переходи к шагу 3.".into())),
            (include_str!("../../tests/fixtures/chatgpt-runner/leader_escape_special.session_messages.json"), Verdict::Blocked(r#"Нужно проверить a < b && c > d, строку "x" и путь C:\tmp"#.into())),
        ] {
            let mut messages = load(fixture);
            // The owner names the replies its evidence proves final (what `ended_message_ids` carries).
            let reply = messages["page"]["messages"].as_array().unwrap().iter().rev().find(|m| m["role"] == "assistant").unwrap()["id"].clone();
            messages["page"]["ended_message_ids"] = json!([reply]);
            let answer = remote_answer(&status, &messages, None, None).unwrap().expect("the ask is answered");
            assert_eq!(parse_verdict(&answer.text), Ok(expected), "{}", answer.text);
        }
    }

    /// The real answers of the OpenCode owner (recorded 23.12, tests/fixtures/opencode-runner): the model ended its turn
    /// with an empty text (assistant, phase stop, text "") and the status says `idle` with `finishedAt` and no event: the
    /// ask used to wait more than six minutes for an answer that would never come.
    #[test]
    fn the_recorded_empty_reply_of_opencode_is_an_answer() {
        let load = |text: &str| -> Value { serde_json::from_str::<Value>(text).unwrap()["result"].clone() };
        let status = load(include_str!("../../tests/fixtures/opencode-runner/opencode_empty_reply.session_status.json"));
        let messages = load(include_str!("../../tests/fixtures/opencode-runner/opencode_empty_reply.session_messages.json"));
        let prompt = "msg_2a0af30a60013SqC0MpJza7LDh";
        let answer = remote_answer(&status, &messages, None, Some(&receipt(prompt))).unwrap().unwrap();
        assert_eq!(answer.message_id, "msg_2a0af30e70016waTzqGHya4n4c");
        assert_eq!(answer.text, "");
        // The turn still running: no answer yet, not an error.
        let mut running = status.clone();
        running["status"] = json!("running");
        running["finishedAt"] = Value::Null;
        assert_eq!(remote_answer(&running, &messages, None, Some(&receipt(prompt))), Ok(None));
    }

    #[test]
    fn table_only_a_finished_turn_can_answer_with_empty_text() {
        let chat = |reply: Value| json!({"page": {"messages": [{"role": "user", "id": "prompt", "text": "prompt"}, reply]}});
        let empty = |phase: Option<&str>| {
            let mut reply = json!({"role": "assistant", "id": "answer-1", "text": ""});
            if let Some(phase) = phase {
                reply["phase"] = json!(phase);
            }
            reply
        };
        let done = json!({"status": "completed"});
        let empty_text = Ok(Some(WorkflowCompletion { message_id: "answer-1".into(), text: String::new() }));
        assert_eq!(remote_answer(&done, &chat(empty(Some("stop"))), Some("answer-1"), None), Ok(None));
        for (status, reply, expected) in [
            (done.clone(), empty(Some("stop")), empty_text),
            (done.clone(), json!({"role":"assistant","id":"answer-1","phase":"stop","text":"","delivery":"async"}), Ok(None)),
            // The turn is still running, or the message is an intermediate one (a tool call): no answer yet.
            (json!({"status": "running"}), empty(Some("stop")), Ok(None)),
            (done.clone(), empty(Some("tool-calls")), Ok(None)),
            (done.clone(), empty(None), Ok(None)),
            (done.clone(), json!({"role": "assistant", "id": "answer-1", "text": "", "phase": "stop", "partial": true}), Ok(None)),
            // A chat's reply that merely shows no text (a background tab's DOM) is no proof of an empty answer.
            (json!({"status": "idle", "turn": "ended"}), empty(None), Ok(None)),
            // With text it is an answer, as before.
            (done.clone(), json!({"role": "assistant", "id": "answer-1", "text": "ok", "phase": "stop"}), Ok(Some(WorkflowCompletion { message_id: "answer-1".into(), text: "ok".into() }))),
        ] {
            assert_eq!(remote_answer(&status, &chat(reply.clone()), None, None), expected, "{status} {reply}");
        }
    }

    /// The runner's cache of a chat that streamed a new turn shows only the older turns (live 23.12): the last assistant
    /// message of the page is then an OLD answer, and an ask must not take it for the answer to its own prompt.
    #[test]
    fn table_the_reply_of_an_ask_is_the_one_after_its_own_prompt() {
        let stale = json!({"page": {"messages": [
            {"role": "user", "id": "old-prompt", "text": "Ответь одним словом: ГРУША"},
            {"role": "assistant", "id": "old-answer", "text": "ГРУША-9199"},
        ]}});
        let current = json!({"page": {"messages": [
            {"role": "user", "id": "old-prompt", "text": "продолжай"},
            {"role": "assistant", "id": "old-answer", "text": "ГРУША-9199"},
            {"role": "user", "id": "own", "text": "продолжай"},
            {"role": "assistant", "id": "thinking", "text": ""},
            {"role": "assistant", "id": "own-answer", "text": " ЯБЛОКО-341 "},
        ]}});
        let waiting = json!({"page": {"messages": [
            {"role": "user", "id": "own", "text": "продолжай"},
        ]}});
        let own = receipt("own");
        for (messages, turn, expected) in [
            // The prompt is not on the page: nothing is the answer yet, and the old one is never taken.
            (&stale, Some(own.as_str()), None),
            // The reply after the same words of an OLDER prompt is not ours either: the receipt decides.
            (&current, Some(own.as_str()), Some("ЯБЛОКО-341")),
            (&waiting, Some(own.as_str()), None),
            // No receipt that names a message: the last assistant message of the chat, as before.
            (&stale, None, Some("ГРУША-9199")),
            (&stale, Some("ahap-receipt:v1:{\"kind\":\"turn\",\"native_id\":\"t\"}"), Some("ГРУША-9199")),
        ] {
            assert_eq!(reply_for_ask(messages, turn).as_deref(), expected, "{turn:?}");
        }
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

    /// Live 23.12: `done` was in, the hidden tab still showed 84 characters of an answer of 2573. The 84 are never the answer.
    #[test]
    fn a_stream_that_ended_does_not_make_a_partial_text_the_answer() {
        let (short, full) = ("a".repeat(84), "b".repeat(2573));
        let rows = |text: &str, ended: &[&str]| json!({"page": {"messages": [
            {"role": "user", "id": "prompt", "text": "prompt"}, {"role": "assistant", "id": "answer-1", "text": text}], "ended_message_ids": ended}});
        let status = json!({"status": "idle", "turn": "ended", "turn_at_ms": 9_000, "status_authoritative": true});
        assert_eq!(remote_answer(&status, &rows(&short, &[]), None, None), Ok(None), "a part of the text, no evidence");
        assert_eq!(remote_answer(&status, &rows(&full, &["answer-1"]), None, None).unwrap().unwrap().text.len(), 2573, "the whole text, with evidence");
        // The older per-tab word (no time) keeps its behaviour.
        let old = json!({"status": "idle", "turn": "ended"});
        assert_eq!(remote_answer(&old, &rows(&short, &[]), None, None).unwrap().unwrap().text.len(), 84);
    }

    /// The held tab's data stopped at the previous answer (`ГРУША`); the stream added the new prompt and its answer
    /// (rows as `answer_events::overlay` builds them). The ask finishes at once with the new answer, not the old one.
    #[test]
    fn rows_laid_over_by_the_stream_finish_the_ask_with_the_new_answer() {
        let rows = json!({"page": {"messages": [
            {"role": "user", "id": "u1", "text": "first prompt"},
            {"role": "assistant", "id": "a1", "text": "ГРУША", "endTurn": true, "completionStatus": "finished_successfully", "phase": "final"},
            {"role": "user", "id": "u2", "text": "second prompt"},
            {"role": "assistant", "id": "a2", "text": "second answer", "endTurn": true, "completionStatus": "finished_successfully", "phase": "final"},
        ]}});
        let status = json!({"status": "idle", "turn": "ended", "turn_at_ms": 9_000, "status_authoritative": true});
        let reply = remote_answer(&status, &rows, None, None).unwrap().unwrap();
        assert_eq!((reply.message_id.as_str(), reply.text.as_str()), ("a2", "second answer"));
        // Without the new rows the old answer would be taken for it: only the new prompt's window may answer.
        let stale = json!({"page": {"messages": rows["page"]["messages"].as_array().unwrap()[..2].to_vec()}});
        let receipt = r#"ahap-receipt:v1:{"kind":"message","native_id":"u2"}"#;
        assert_eq!(reply_for_ask(&stale, Some(receipt)), None);
        assert_eq!(reply_for_ask(&rows, Some(receipt)).as_deref(), Some("second answer"));
    }
}

#[cfg(test)]
mod observed_prompt_tests {
    use super::*;

    #[test]
    fn observed_prompt_uses_only_its_own_confirmed_answer_without_native_receipt() {
        let page = json!({"page":{"messages":[
            {"role":"user","id":"old","text":"same"},
            {"role":"assistant","id":"old-answer","text":"old","endTurn":true,"completionStatus":"finished_successfully"},
            {"role":"user","id":"observed","text":"same"},
            {"role":"assistant","id":"right","text":"right","endTurn":true,"completionStatus":"finished_successfully"},
            {"role":"user","id":"other","text":"different"},
            {"role":"assistant","id":"wrong","text":"wrong","endTurn":true,"completionStatus":"finished_successfully"}
        ]}});
        let status = json!({"status":"idle","turn":"ended"});
        assert_eq!(remote_observed_answer(&status,&page,None,"observed").unwrap().unwrap().message_id, "right");
        assert_eq!(remote_observed_answer(&status,&page,None,"missing"),Ok(None));
        let mut partial = page.clone();
        partial["page"]["messages"][3]["endTurn"]=json!(false);
        assert_eq!(remote_observed_answer(&status,&partial,None,"observed"),Ok(None));
        let mut duplicate = page.clone();
        duplicate["page"]["messages"][4]["id"]=json!("observed");
        assert_eq!(remote_observed_answer(&status,&duplicate,None,"observed"),Ok(None));
    }
}
