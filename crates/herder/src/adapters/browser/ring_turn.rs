//! The turn of a chat from the browser's own ring of script events, whichever tab (or none) the runner holds.
//! The MAIN-world script of every ChatGPT tab of the profile reports `conversation` and `done` there, so a status
//! read of a chat the runner holds no tab for still knows whether its turn ended, without any request to the site.
use super::page::call_mcp;
use crate::{adapters::chatgpt::network_events, application::browser_chat_parent::BrowserMcp};
use serde_json::{Value, json};
use std::sync::Arc;

const PAGE: u64 = 500;
/// How many pages of the ring one read walks (the ring is read from its start; the newest event comes last).
const PAGES: usize = 12;

/// Pure: the turn word the events say about `chat` (the last event of the chat wins), `None` when they say nothing.
pub(super) fn turn_label(items: &[Value], chat: &str) -> Option<&'static str> {
    network_events::turn_of(&network_events::parse_all(items), chat).label()
}

/// Pure: the word and the time (milliseconds) of the last `conversation`/`done` event of the chat. A reader compares
/// the time with the moment its prompt was accepted: a `done` from before it belongs to an older turn.
pub(super) fn turn_at(items: &[Value], chat: &str) -> Option<(&'static str, u64)> {
    let label = turn_label(items, chat)?;
    let at = items.iter().rev().find(|event| matches!(event["name"].as_str(), Some("conversation" | "done")) && event["data"]["conversationId"] == chat)?["ts"].as_u64()?;
    Some((label, at))
}

/// `None` when the ring cannot be read or has nothing about the chat.
pub(super) async fn of(mcp: Arc<dyn BrowserMcp + Send + Sync>, browser: &str, chat: &str) -> Option<(&'static str, u64)> {
    let mut items: Vec<Value> = Vec::new();
    let mut since = 0u64;
    for _ in 0..PAGES {
        let reply = call_mcp(mcp.clone(), "browser_script_events", json!({"browserId": browser, "since": since, "waitMs": 0, "limit": PAGE})).await.ok()?;
        let page = reply["events"].as_array()?;
        let next = reply["next"].as_u64().unwrap_or(since);
        items.extend(page.iter().filter(|event| event["data"]["conversationId"] == chat || event["name"] == "done").cloned());
        if page.len() < PAGE as usize || next <= since {
            break;
        }
        since = next;
    }
    turn_at(&items, chat)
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
