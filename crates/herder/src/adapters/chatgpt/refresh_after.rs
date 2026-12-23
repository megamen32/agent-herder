//! One refetch of a held chat after the page's stream said `done`. The page cache of a tab that streamed the turn
//! never receives its end (`end_turn`, `finished_successfully`), so a text read from it may be a part of the answer.
//! The page's own conversation request, made once per `done`, carries the end. Pure: the clock, the events and the
//! cooldown are arguments.
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Mutex};

/// The `done` of each chat (by tab and chat) a refetch was already asked for.
static HANDLED: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Pure: the time of the `done` to refetch for, `None` when there is none, it was handled, or the profile is cooling.
pub fn due(ended_at: Option<u64>, handled: Option<u64>, cooling: bool) -> Option<u64> {
    ended_at.filter(|at| !cooling && handled.is_none_or(|done| *at > done))
}

/// Pure: the `done` of the chat among raw script events of its tab, only when the turn ended for sure.
pub fn ended_at(items: &[Value], chat: &str) -> Option<u64> {
    super::network_events::turn_at(items, chat).filter(|(label, _)| *label == "ended").map(|(_, at)| at)
}

/// Books the refetch for `key`: `true` once per `done`.
pub fn book(key: &str, ended_at: Option<u64>, cooling: bool) -> Option<u64> {
    let mut guard = HANDLED.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    let at = due(ended_at, map.get(key).copied(), cooling)?;
    map.insert(key.to_owned(), at);
    Some(at)
}

/// The request parameter that asks the page script for it.
pub fn param(at: Option<u64>) -> Value {
    at.map_or(Value::Null, |at| json!(at))
}

#[cfg(not(test))]
fn cooling(profile: &str) -> bool {
    super::cooldown_remaining(profile).is_some()
}
#[cfg(test)]
fn cooling(_: &str) -> bool {
    false
}

impl super::ChatGptReader {
    /// The `done` of this chat's turn the page cache has not been refetched for, once; `None` otherwise (also when the
    /// tab has no script, so no event). The read then asks the page to fetch the conversation once.
    pub(crate) async fn refresh_after(&mut self, chat: &str) -> Option<u64> {
        let (items, _) = self.cdp.network_events(0).await?;
        let ended = ended_at(&items, chat);
        let cooling = cooling(&self.cdp.identity().browser_context_id);
        book(&format!("{}:{chat}", self.cdp.identity().target_id), ended, cooling)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_a_done_is_refetched_once_and_never_while_cooling() {
        for (ended, handled, cooling, expected) in [
            (None, None, false, None),
            (Some(10), None, false, Some(10)),
            (Some(10), Some(10), false, None),
            (Some(20), Some(10), false, Some(20)),
            (Some(10), Some(20), false, None),
            (Some(10), None, true, None),
        ] {
            assert_eq!(due(ended, handled, cooling), expected, "{ended:?} {handled:?} {cooling}");
        }
    }

    #[test]
    fn a_done_is_booked_once_per_tab_and_chat() {
        assert_eq!(book("tab-1:chat", Some(10), false), Some(10));
        assert_eq!(book("tab-1:chat", Some(10), false), None);
        assert_eq!(book("tab-2:chat", Some(10), false), Some(10));
        assert_eq!(book("tab-1:chat", Some(30), true), None, "a cooling profile is not asked, and the done stays unbooked");
        assert_eq!(book("tab-1:chat", Some(30), false), Some(30));
    }

    #[test]
    fn only_a_sure_end_of_the_chat_counts() {
        const C: &str = "6b26a218-9318-83eb-be97-1b9b22e4ae43";
        const OTHER: &str = "6b26a218-9318-83eb-be97-1b9b22e4ae44";
        let done = |id: &str, ts: u64, uncertain: bool| json!({"name": "done", "ts": ts, "data": {"conversationId": id, "reason": "turn_complete", "uncertain": uncertain}});
        let conversation = |id: &str, ts: u64| json!({"name": "conversation", "ts": ts, "data": {"conversationId": id, "startedAt": 1}});
        assert_eq!(ended_at(&[conversation(C, 1), done(C, 5, false)], C), Some(5));
        assert_eq!(ended_at(&[conversation(C, 1), done(C, 5, true)], C), None);
        assert_eq!(ended_at(&[conversation(C, 1), done(C, 5, false), conversation(C, 9)], C), None, "a new turn runs");
        assert_eq!(ended_at(&[done(OTHER, 5, false)], C), None);
    }
}
