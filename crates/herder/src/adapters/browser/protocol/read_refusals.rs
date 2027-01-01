//! A read of a chat that was just refused is refused again at once. The callers that poll (the scan, the watchdog, an ask
//! loop) repeat a read every ~2 s and each repeat of a chat nobody shows, or whose turn is running, cost the runner 1.5-2 s
//! of tab probing and ring walks before it said the same "unavailable" (live 25.12 05:20: one chat five times in a row, 8-16 s
//! of a serial runner). Within `WINDOW` of a refusal the answer is the same refusal, without the work. A good read clears it.
use serde_json::Value;
use std::{collections::HashMap, sync::{Mutex, OnceLock}, time::{SystemTime, UNIX_EPOCH}};

pub(super) const WINDOW_MS: u64 = 3_000;

/// The refused chats by their id, with when.
#[derive(Default)]
pub(super) struct Refused(HashMap<String, u64>);

impl Refused {
    pub(super) fn refuse(&mut self, chat: &str, now: u64) {
        if self.0.len() > 512 { self.0.retain(|_, at| now.saturating_sub(*at) < WINDOW_MS); }
        self.0.insert(chat.to_owned(), now);
    }
    pub(super) fn clear(&mut self, chat: &str) {
        self.0.remove(chat);
    }
    pub(super) fn recent(&self, chat: &str, now: u64) -> bool {
        self.0.get(chat).is_some_and(|at| now.saturating_sub(*at) < WINDOW_MS)
    }
}

/// Pure: the chat a plain read names. Both recovery and confirmation of an
/// exact input must consult their own source, not a past plain read refusal.
pub(super) fn chat_of(params: &Value) -> Option<&str> {
    if params.get("recoverInputId").is_some() || params.get("confirmMessageId").is_some() { return None; }
    ["sessionId", "id", "session"].iter().find_map(|key| params[*key].as_str())
}

fn book() -> &'static Mutex<Refused> {
    static BOOK: OnceLock<Mutex<Refused>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Effects at the edge. A no-op in tests: the book is process-wide and tests reuse chat ids for different worlds.
pub(super) fn recently_refused(params: &Value) -> bool {
    !cfg!(test) && chat_of(params).is_some_and(|chat| book().lock().is_ok_and(|b| b.recent(chat, now_ms())))
}

pub(super) fn note(params: &Value, refused: bool) {
    if cfg!(test) { return; }
    let Some(chat) = chat_of(params) else { return };
    if let Ok(mut b) = book().lock() {
        if refused { b.refuse(chat, now_ms()) } else { b.clear(chat) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_refusal_stands_for_three_seconds_and_a_good_read_clears_it() {
        let mut book = Refused::default();
        assert!(!book.recent("c", 10_000));
        book.refuse("c", 10_000);
        assert!(book.recent("c", 10_000 + WINDOW_MS - 1));
        assert!(!book.recent("c", 10_000 + WINDOW_MS), "after the window the chat is read again");
        assert!(!book.recent("other", 10_500));
        book.refuse("c", 20_000);
        book.clear("c");
        assert!(!book.recent("c", 20_001));
    }

    #[test]
    fn only_a_plain_read_is_shortcut() {
        assert_eq!(chat_of(&json!({"id": "chatgpt::abc"})), Some("chatgpt::abc"));
        assert_eq!(chat_of(&json!({"id": "x", "recoverInputId": "k"})), None);
        assert_eq!(chat_of(&json!({"id": "x", "confirmMessageId": "m"})), None);
        assert_eq!(chat_of(&json!({})), None);
    }
}
