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

/// Pure: a settled read worth keeping: idle, and either its turn ended at a known time, or the ring knows nothing of the chat.
/// The silence of the ring proves little (a tab without the script, events lost), so such a read stands only for the hard
/// limit of `QUIET_FOR_MS`, and a send of ours drops it at once (`forget`).
pub(super) fn storable(value: &Value) -> bool {
    let ended = value["turn"] == "ended" && value["turn_at_ms"].as_u64().is_some();
    value["status"] == "idle" && value.get("cacheMiss").is_none() && (ended || value.get("turn").is_none_or(Value::is_null))
}

/// Pure: the kept read still stands for a poll now: young enough, and the ring's latest word on the chat is still the same
/// end of turn (nothing newer happened).
pub(super) fn reuse(entry: &Entry, now_ms: u64, ring: Option<(&str, u64)>) -> bool {
    if now_ms.saturating_sub(entry.at_ms) >= QUIET_FOR_MS {
        return false;
    }
    match (entry.value["turn_at_ms"].as_u64(), ring) {
        (Some(kept), Some((label, at))) => label == "ended" && kept == at,
        // Kept with no word of the ring about the chat: it stands while the ring still has none.
        (None, None) => true,
        _ => false,
    }
}

/// Our own send into the chat (or anything else that changes it from here): the kept read no longer stands.
pub(in crate::adapters::browser) fn forget(chat: &str) {
    if let Some(map) = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_mut() {
        map.remove(&key(chat, true));
        map.remove(&key(chat, false));
    }
}

/// The two shapes of a status answer (the display one with the text, the sample one for the watchdog) are kept apart.
pub(super) fn key(chat: &str, display: bool) -> String {
    if display { format!("{chat}#display") } else { chat.to_owned() }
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
            (json!({"status": "idle", "assistant": "x"}), true),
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
    fn a_kept_read_of_a_chat_the_ring_never_mentioned_stands_while_the_ring_stays_silent_and_for_thirty_seconds_at_most() {
        let entry = Entry { value: json!({"id": "c", "status": "idle", "assistant": "x"}), at_ms: 1_000 };
        assert!(reuse(&entry, 2_000, None));
        assert!(!reuse(&entry, 2_000, Some(("running", 1_900))), "the chat had a turn since");
        assert!(!reuse(&entry, 2_000, Some(("ended", 1_900))), "the chat had a turn since");
        assert!(!reuse(&entry, 1_000 + QUIET_FOR_MS, None), "a human in a tab without the script shows within the limit");
    }

    #[test]
    fn a_send_into_the_chat_drops_the_kept_read_at_once() {
        remember(&key("quiet-send", false), &idle(5), 10);
        remember(&key("quiet-send", true), &idle(5), 10);
        assert!(recall(&key("quiet-send", false)).is_some() && recall(&key("quiet-send", true)).is_some());
        forget("quiet-send");
        assert!(recall(&key("quiet-send", false)).is_none() && recall(&key("quiet-send", true)).is_none(), "after our send the old idle must not be given");
        assert_ne!(key("c", true), key("c", false), "the display answer and the sample are different answers");
        forget("quiet-never-kept");
    }

    #[test]
    fn a_chat_that_stopped_being_settled_is_forgotten() {
        remember("quiet-chat", &idle(5), 10);
        assert!(recall("quiet-chat").is_some());
        remember("quiet-chat", &json!({"status": "running", "turn": "running", "turn_at_ms": 9}), 20);
        assert!(recall("quiet-chat").is_none());
    }
}
