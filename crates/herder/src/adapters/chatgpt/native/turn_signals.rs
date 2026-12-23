//! What the page's own answer stream says about a chat the runner holds a leased tab for: whether its
//! turn is running or has ended, and whether the page saw a 429 (then our own reads back off too).
//! Events come from the MAIN-world script of our lease (`assets/chatgpt-network.js`); no request is made.
use super::super::network_events::{self, Turn};
use super::super::{ChatGptReader, throttle};
use serde_json::Value;
use std::{collections::HashMap, sync::Mutex};

pub(crate) struct Signals {
    pub turn: Turn,
}

/// How many 429s of a tab were already acted on: an old event must not arm the cooldown again.
static HANDLED: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);

/// Pure: `(turn of the chat, number of 429s in the batch)`.
fn read(items: &[Value], chat: &str) -> (Turn, usize) {
    let events = network_events::parse_all(items);
    let limits = events.iter().filter(|e| matches!(e, network_events::Event::Failed { status: Some(429) })).count();
    (network_events::turn_of(&events, chat), limits)
}

/// Pure: the new total and whether it grew past what was handled before.
fn grew(handled: usize, now: usize) -> (usize, bool) {
    (now.max(handled), now > handled)
}

impl ChatGptReader {
    /// `None` when the tab has no script or the read failed (the caller then relies on the page itself).
    pub(crate) async fn page_signals(&mut self, chat: &str) -> Option<Signals> {
        let (items, _) = self.cdp.network_events(0).await?;
        let items = crate::adapters::browser::page::settled::complete(items, chat);
        let (turn, limits) = read(&items, chat);
        let target = self.identity().target_id.clone();
        let new = {
            let mut guard = HANDLED.lock().unwrap_or_else(|e| e.into_inner());
            let map = guard.get_or_insert_with(HashMap::new);
            let (total, new) = grew(map.get(&target).copied().unwrap_or(0), limits);
            map.insert(target, total);
            new
        };
        if new {
            throttle::page_rate_limited(&self.cdp.identity().browser_context_id).await;
        }
        Some(Signals { turn })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CHAT: &str = "6b26a218-9318-83eb-be97-1b9b22e4ae43";

    #[test]
    fn table_a_batch_gives_the_turn_and_counts_429s() {
        let conv = json!({"name": "conversation", "data": {"conversationId": CHAT, "startedAt": 5}});
        let done = json!({"name": "done", "data": {"conversationId": CHAT, "reason": "turn_complete"}});
        let limit = json!({"name": "error", "data": {"status": 429}});
        let other = json!({"name": "error", "data": {"status": 500}});
        for (items, turn, limits) in [
            (vec![], Turn::Unknown, 0),
            (vec![conv.clone()], Turn::Running, 0),
            (vec![conv.clone(), done.clone()], Turn::Ended { sure: true }, 0),
            (vec![conv.clone(), limit.clone(), limit.clone(), other], Turn::Running, 2),
        ] {
            assert_eq!(read(&items, CHAT), (turn, limits));
        }
    }

    #[test]
    fn table_only_a_growing_count_of_429s_is_new() {
        for (handled, now, expected) in [(0, 0, (0, false)), (0, 1, (1, true)), (1, 1, (1, false)), (2, 1, (2, false)), (1, 3, (3, true))] {
            assert_eq!(grew(handled, now), expected, "{handled} {now}");
        }
    }
}
