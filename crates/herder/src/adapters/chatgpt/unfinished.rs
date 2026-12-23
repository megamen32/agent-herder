//! The unfinished work of ChatGPT chats, as the autopilot recorded it. The site itself
//! keeps no goal and no to-do list. Pure: the caller reads the workflow state.
use crate::domain::unfinished::{Evidence, State, clip};
use serde_json::Value;

/// The workflow whose durable state holds one record per chat.
pub const WORKFLOW: &str = "autopilot-discovery";
const CHAT_KEY: &str = "autopilot/chat/";
const TITLE_CHARS: usize = 80;
/// The stop reasons of `autopilot_loop` that leave nothing open: the task is done, or a person ended it.
const FINISHED: &[&str] = &["done", "disabled by human"];

/// A chat the autopilot still works on, has queued, or stopped before the end.
fn state(record: &Value) -> Option<State> {
    let queued = record["queue"].as_array().is_some_and(|q| !q.is_empty());
    if !record["active"].is_null() || queued {
        return Some(State::Active);
    }
    let reason = record["last_stop"]["reason"].as_str()?;
    (!FINISHED.contains(&reason)).then_some(State::Stopped)
}

/// The last message of the user before the command is the task. A stopped run left its own.
fn task(record: &Value) -> Option<String> {
    [&record["active"]["start"], &record["queue"][0]]
        .into_iter()
        .find_map(|start| {
            let hint = start["hint"].as_str().filter(|h| !h.trim().is_empty());
            let asked = start["preceding"].as_array()?.iter().rev();
            let asked = asked.filter(|m| m["role"] == "user").find_map(|m| m["text"].as_str());
            hint.or(asked).map(str::to_owned)
        })
        .or_else(|| record["last_stop"]["task"].as_str().map(str::to_owned))
}

/// When the chat itself last moved. The write time of the record is not it: the sweep
/// writes the record on every look.
fn moved_at_ms(record: &Value) -> Option<i64> {
    let answered = record["last_answer"]["create_time"].as_f64();
    let stopped = record["last_stop"]["at"].as_f64();
    answered.or(stopped).map(|seconds| (seconds * 1000.0) as i64)
}

/// The session id the ChatGPT adapter publishes for this chat (`sessions.rs::public_route`).
fn native_id(chat: &str) -> String {
    format!("chatgpt::{chat}")
}

/// The chats of the state answer, `{"state":[{"key", "value"}]}`.
pub fn from_state(answer: &Value) -> Result<Vec<Evidence>, &'static str> {
    let rows = answer["state"].as_array().ok_or("invalid_state")?;
    Ok(rows
        .iter()
        .filter(|row| row["key"].as_str().is_some_and(|k| k.starts_with(CHAT_KEY)))
        .filter_map(|row| {
            let record = &row["value"];
            let answer = record["last_answer"]["text"].as_str().unwrap_or_default();
            let task = task(record);
            Some(Evidence {
                id: native_id(record["chat"].as_str()?),
                title: clip(task.as_deref().unwrap_or(answer), TITLE_CHARS),
                moved_at_ms: moved_at_ms(record).unwrap_or(0),
                goal: Some((task.unwrap_or_default(), state(record)?)),
                ..Evidence::default()
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_chat_with_unfinished_work_has_a_state() {
        for (record, expected) in [
            (json!({"active": null, "queue": []}), None),
            (json!({"active": {"start": {}}, "queue": []}), Some(State::Active)),
            (json!({"queue": [{}]}), Some(State::Active)),
            (json!({"last_stop": {"reason": "progress timed out"}}), Some(State::Stopped)),
            (json!({"last_stop": {"reason": "done"}}), None),
            (json!({"last_stop": {"reason": "disabled by human"}}), None),
        ] {
            assert_eq!(state(&record), expected, "{record}");
        }
    }

    #[test]
    fn the_task_and_the_time_come_from_the_chat_and_not_from_the_sweep() {
        let answer = json!({"state": [
            {"key": "autopilot/pace/p", "value": {"chat": "x", "queue": [{}]}},
            {"key": "autopilot/chat/1", "last_writer_at_ms": 9_000_000, "value": {
                "chat": "c1",
                "last_answer": {"text": "step 1", "create_time": 12.5},
                "last_stop": {"reason": "old", "at": 99},
                "queue": [{"hint": null, "preceding": [{"role": "user", "text": "three steps"}]}],
            }},
            {"key": "autopilot/chat/2", "value": {"chat": "c2", "queue": []}},
            {"key": "autopilot/chat/3", "value": {"chat": "c3", "queue": [],
                "last_answer": {"text": "a fragment"},
                "last_stop": {"reason": "progress timed out", "at": 7, "task": "ship it"}}},
        ]});
        let found = from_state(&answer).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!((found[1].title.as_str(), &found[1].goal), ("ship it", &Some(("ship it".into(), State::Stopped))));
        assert_eq!((found[0].id.as_str(), found[0].moved_at_ms), ("chatgpt::c1", 12_500));
        assert_eq!(found[0].goal, Some(("three steps".into(), State::Active)));
        assert_eq!(from_state(&json!({})), Err("invalid_state"));
    }
}
