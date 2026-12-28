//! The turn of a chat from the browser's own ring of script events, whichever tab (or none) the runner holds.
//! The MAIN-world script of every ChatGPT tab of the profile reports `conversation` and `done` there, so a status
//! read of a chat the runner holds no tab for still knows whether its turn ended, without any request to the site.
use crate::{adapters::chatgpt::network_events, application::browser_chat_parent::BrowserMcp};
use serde_json::{Value, json};
use std::sync::Arc;

/// Pure: the turn word the events say about `chat` (the last event of the chat wins), `None` when they say nothing.
pub(super) fn turn_label(items: &[Value], chat: &str) -> Option<&'static str> {
    network_events::turn_of(&network_events::parse_all(items), chat).label()
}

/// Pure: see `network_events::turn_at`.
pub(super) fn turn_at(items: &[Value], chat: &str) -> Option<(&'static str, u64)> {
    network_events::turn_at(items, chat)
}

/// Pure: the status of a display read. A page that shows no stop button and no answer yet while the ring says the turn is
/// running (the stream of this chat is open: the send was accepted, the answer has not come) is still `running`, never an
/// `idle` with no text (that reads as "the turn ended without an answer"). A shown answer keeps the page's own word.
pub(super) fn settled_status(status: &'static str, turn: Option<&str>, assistant: Option<&str>) -> &'static str {
    if status == "idle" && turn == Some("running") && assistant.is_none_or(|text| text.trim().is_empty()) { "running" } else { status }
}

#[test]
fn an_idle_page_with_no_answer_while_the_stream_is_open_is_running() {
    for (status, turn, assistant, expected) in [
        ("idle", Some("running"), None, "running"),
        ("idle", Some("running"), Some("  "), "running"),
        ("idle", Some("running"), Some("answer"), "idle"),
        ("idle", Some("ended"), None, "idle"),
        ("idle", None, None, "idle"),
        ("unknown", Some("running"), None, "unknown"),
        ("running", Some("ended"), None, "running"),
    ] {
        assert_eq!(settled_status(status, turn, assistant), expected, "{status} {turn:?} {assistant:?}");
    }
}

/// `None` when the ring cannot be read or has nothing about the chat.
pub(super) async fn of(mcp: Arc<dyn BrowserMcp + Send + Sync>, browser: &str, chat: &str) -> Option<(&'static str, u64)> {
    turn_at(&super::page::ring_events(mcp, browser, chat).await?, chat)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = "6b26a218-9318-83eb-be97-1b9b22e4ae43";

    #[test]
    fn the_last_event_of_the_chat_decides_and_other_chats_do_not() {
        let conversation = |id: &str| json!({"name": "conversation", "data": {"conversationId": id, "startedAt": 5}});
        let done = |id: &str| json!({"name": "done", "data": {"conversationId": id, "reason": "turn_complete"}});
        for (items, expected) in [
            (vec![], None),
            (vec![conversation(CHAT)], Some("running")),
            (vec![conversation(CHAT), done(CHAT)], Some("ended")),
            (vec![conversation(CHAT), done(CHAT), conversation(CHAT)], Some("running")),
            (vec![conversation("other"), done("other")], None),
            (vec![conversation(CHAT), done("other")], Some("running")),
        ] {
            assert_eq!(turn_label(&items, CHAT), expected, "{items:?}");
        }
    }

    #[test]
    fn the_time_is_the_one_of_the_last_event_of_the_chat() {
        let conversation = |id: &str, ts: u64| json!({"name": "conversation", "ts": ts, "data": {"conversationId": id, "startedAt": 5}});
        let done = |id: &str, ts: u64| json!({"name": "done", "ts": ts, "data": {"conversationId": id, "reason": "turn_complete"}});
        assert_eq!(turn_at(&[conversation(CHAT, 10), done(CHAT, 20), done("other", 30)], CHAT), Some(("ended", 20)));
        assert_eq!(turn_at(&[conversation(CHAT, 10), done(CHAT, 20), conversation(CHAT, 40)], CHAT), Some(("running", 40)));
        assert_eq!(turn_at(&[json!({"name": "conversation", "data": {"conversationId": CHAT}})], CHAT), None, "no time, no answer");
        assert_eq!(turn_at(&[], CHAT), None);
    }

    /// A ring of 1200 events where the chat's own events are the first and the very last: the walk reaches the newest.
    struct Ring(Vec<Value>);
    impl BrowserMcp for Ring {
        fn call(&self, tool: &str, args: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
            assert_eq!(tool, "browser_script_events");
            let since = args["since"].as_u64().unwrap() as usize;
            let limit = args["limit"].as_u64().unwrap() as usize;
            let page: Vec<Value> = self.0.iter().skip(since).take(limit).cloned().collect();
            Ok(json!({"events": page, "next": since + limit.min(self.0.len().saturating_sub(since))}))
        }
    }

    #[tokio::test]
    async fn the_walk_reaches_the_newest_event_of_a_long_ring() {
        let mut events = vec![json!({"name": "conversation", "data": {"conversationId": CHAT, "startedAt": 1}})];
        events.extend((0..1198).map(|i| json!({"name": "ready", "data": {"href": format!("https://chatgpt.com/{i}")}})));
        events.push(json!({"name": "done", "ts": 1_999, "data": {"conversationId": CHAT, "reason": "turn_complete"}}));
        let ring: Arc<dyn BrowserMcp + Send + Sync> = Arc::new(Ring(events));
        assert_eq!(of(ring.clone(), "browser", CHAT).await, Some(("ended", 1_999)));
        assert_eq!(of(ring, "browser", "unknown-chat").await, None);
    }
}
