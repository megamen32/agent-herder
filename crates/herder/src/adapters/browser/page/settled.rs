//! Turns whose end the page's script never reported (a lost `done`) and one page read proved. The proof stands in for the
//! lost event in every later reading of the browser's events: the turn is over for the status, for the reads the running
//! turn kept away, and for the hold of the tab. Without it only the one status that made the read said so.
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Mutex};

/// The proved end of the turn of a chat that started at `turn_at`.
#[derive(Clone)]
struct End {
    turn_at: u64,
    at: u64,
    answer: String,
}

static ENDS: Mutex<Option<HashMap<String, End>>> = Mutex::new(None);

/// Records the end of the turn of `chat` that started at `turn_at`: `answer` is its last message, `at` the time of the read.
pub(in crate::adapters::browser) fn record(chat: &str, turn_at: u64, at: u64, answer: &str) {
    let mut ends = ENDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    ends.get_or_insert_with(HashMap::new).insert(chat.to_owned(), End { turn_at, at, answer: answer.to_owned() });
}

/// `items` with the recorded end of the turn of `chat`, when the script itself has not said more since.
pub(crate) fn complete(items: Vec<Value>, chat: &str) -> Vec<Value> {
    let ends = ENDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    match ends.as_ref().and_then(|ends| ends.get(chat)) {
        Some(end) => with_end(items, chat, end),
        None => items,
    }
}

/// Pure: the end goes last, but only after the turn it was read for: a newer turn, or the script's own `done`, wins.
fn with_end(mut items: Vec<Value>, chat: &str, end: &End) -> Vec<Value> {
    let last = items.iter().rev().find(|event| matches!(event["name"].as_str(), Some("conversation" | "done")) && event["data"]["conversationId"] == chat);
    // The turn went on after the read (new answers, a prompt, an end of the stream): the proof no longer stands.
    let went_on = items.iter().any(|event| event["data"]["conversationId"] == chat && event["ts"].as_u64().is_some_and(|ts| ts > end.at)
        && matches!(event["name"].as_str(), Some("answer" | "prompt" | "silent" | "stream_end" | "stream_error")));
    if !went_on && last.is_some_and(|event| event["name"] == "conversation" && event["ts"].as_u64() == Some(end.turn_at)) {
        items.push(json!({"name": "done", "ts": end.at, "data": {"conversationId": chat, "reason": "page_read", "currentMessageId": end.answer}}));
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = "6b26ccc5-cc68-83ed-8328-7ccfd1d063c0";
    const OTHER: &str = "6b26ccc5-cc68-83ed-8328-7ccfd1d063c1";

    #[test]
    fn table_a_proved_end_stands_in_for_a_lost_done_of_its_own_turn_only() {
        let event = |name: &str, chat: &str, ts: u64| json!({"name": name, "ts": ts, "data": {"conversationId": chat, "startedAt": ts}});
        let end = End { turn_at: 10, at: 90, answer: "a1".into() };
        for (name, items, ended) in [
            ("the lost end", vec![event("conversation", CHAT, 10), event("prompt", CHAT, 11)], true),
            ("a newer turn", vec![event("conversation", CHAT, 10), event("conversation", CHAT, 95)], false),
            ("the script said it after all", vec![event("conversation", CHAT, 10), event("done", CHAT, 20)], false),
            ("the turn went on after the read", vec![event("conversation", CHAT, 10), event("answer", CHAT, 120)], false),
            ("an answer of the turn from before the read", vec![event("conversation", CHAT, 10), event("answer", CHAT, 50)], true),
            ("another chat", vec![event("conversation", OTHER, 10)], false),
            ("no events left", vec![], false),
        ] {
            let count = items.len();
            let read = with_end(items, CHAT, &end);
            assert_eq!(read.len(), count + usize::from(ended), "{name}");
            if ended {
                assert_eq!(crate::adapters::chatgpt::network_events::turn_at(&read, CHAT), Some(("ended", 90)), "{name}");
            }
        }
    }

    #[test]
    fn a_recorded_end_is_seen_by_every_later_reading() {
        let items = vec![json!({"name": "conversation", "ts": 10, "data": {"conversationId": "settled-chat"}})];
        assert_eq!(complete(items.clone(), "settled-chat").len(), 1);
        record("settled-chat", 10, 90, "a1");
        assert_eq!(complete(items, "settled-chat").len(), 2);
    }
}
