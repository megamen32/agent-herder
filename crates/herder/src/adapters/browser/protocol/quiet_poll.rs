//! A status poll of a chat whose turn ended and that nothing touched since is answered from the last real read: no claim of
//! the tab, no page read (live 23.12: 140 claims in five minutes for one idle chat). The page script's own events say
//! whether anything happened: a newer `conversation` or `done` in the ring ends the reuse at once.
use super::Value;
use std::{collections::HashMap, sync::Mutex};

/// How long a real read stands in for the polls that follow it.
pub(super) const QUIET_FOR_MS: u64 = 30_000;

#[derive(Clone)]
pub(super) struct Entry {
    pub(super) value: Value,
    pub(super) at_ms: u64,
}

static LAST: Mutex<Option<HashMap<String, Entry>>> = Mutex::new(None);

/// Pure: a settled read worth keeping: idle, its turn ended, and the time of that end is known.
pub(super) fn storable(value: &Value) -> bool {
    value["status"] == "idle" && value["turn"] == "ended" && value["turn_at_ms"].as_u64().is_some() && value.get("cacheMiss").is_none()
}

/// Pure: the kept read still stands for a poll now: young enough, and the ring's latest word on the chat is still the same
/// end of turn (nothing newer happened).
pub(super) fn reuse(entry: &Entry, now_ms: u64, ring: Option<(&str, u64)>) -> bool {
    now_ms.saturating_sub(entry.at_ms) < QUIET_FOR_MS && ring.is_some_and(|(label, at)| label == "ended" && entry.value["turn_at_ms"].as_u64() == Some(at))
}

pub(super) fn recall(chat: &str) -> Option<Entry> {
    LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().and_then(|map| map.get(chat).cloned())
}

pub(super) fn remember(chat: &str, value: &Value, now_ms: u64) {
    let mut last = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let map = last.get_or_insert_with(HashMap::new);
    if storable(value) {
        map.insert(chat.to_owned(), Entry { value: value.clone(), at_ms: now_ms });
    } else {
        map.remove(chat);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn idle(turn_at: u64) -> Value {
        json!({"id": "c", "status": "idle", "turn": "ended", "turn_at_ms": turn_at, "assistant": "x"})
    }

    #[test]
    fn table_only_a_settled_idle_read_with_a_known_end_is_kept() {
        for (value, expected) in [
            (idle(5), true),
            (json!({"status": "idle", "turn": "ended"}), false),
            (json!({"status": "running", "turn": "running", "turn_at_ms": 5}), false),
            (json!({"status": "unknown", "cacheMiss": "no_mounted_tab", "turn": "ended", "turn_at_ms": 5}), false),
            (json!({"status": "idle", "turn": "ended", "turn_at_ms": 5, "cacheMiss": "x"}), false),
        ] {
            assert_eq!(storable(&value), expected, "{value}");
        }
    }

    #[test]
    fn table_a_kept_read_stands_for_polls_only_while_young_and_while_the_ring_says_nothing_new() {
        let entry = Entry { value: idle(500), at_ms: 1_000 };
        for (now, ring, expected) in [
            (1_000 + QUIET_FOR_MS - 1, Some(("ended", 500)), true),
            (1_000 + QUIET_FOR_MS, Some(("ended", 500)), false),
            (2_000, Some(("running", 1_900)), false),
            (2_000, Some(("ended", 1_900)), false),
            (2_000, None, false),
        ] {
            assert_eq!(reuse(&entry, now, ring), expected, "{now} {ring:?}");
        }
    }

    #[test]
    fn a_chat_that_stopped_being_settled_is_forgotten() {
        remember("quiet-chat", &idle(5), 10);
        assert!(recall("quiet-chat").is_some());
        remember("quiet-chat", &json!({"status": "running", "turn": "running", "turn_at_ms": 9}), 20);
        assert!(recall("quiet-chat").is_none());
    }
}
