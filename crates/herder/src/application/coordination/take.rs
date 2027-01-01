//! The owner and the letters of other agents share one chat with a Dot. `/take`
//! in that chat means "it is mine now": letters wait in the mail. `/work` gives
//! it back, and so does an hour without a word from the owner. The chat itself
//! is the record, so nothing is stored and nothing can be left behind.

use super::mailbox_notice::is_letter;
use crate::application::session_children::activity_ms;
use serde_json::Value;

/// How long `/take` holds after the owner's last message there.
const HOLD_MS: u64 = 60 * 60 * 1000;
/// Messages read back: an hour of talk with a talkative Dot.
pub const LAST: usize = 100;
/// How soon a taken chat is looked at again while letters wait for it.
pub const RECHECK_MS: i64 = 60_000;

/// What the owner's message does to the state of the chat.
fn command(text: &str) -> Option<bool> {
    match text.split_whitespace().next()?.to_lowercase().as_str() {
        "/take" => Some(true),
        "/work" => Some(false),
        _ => None,
    }
}

pub(super) fn message_rows(page: &Value) -> Option<&[Value]> {
    page["page"]["messages"].as_array().or_else(|| page["messages"].as_array()).map(Vec::as_slice)
}

/// The same owner-message stream drives /take and /main.
pub(super) fn owner_messages(page: &Value) -> impl Iterator<Item = (u64, &str)> {
    let rows = message_rows(page);
    rows.into_iter().flatten().filter_map(|row| {
        let text = row["text"].as_str().filter(|text| row["role"] == "user" && !is_letter(text.trim_start()))?;
        Some((activity_ms(&row["timestamp"])?, text))
    })
}

/// Pure: whether the owner has the chat now, from the answer of
/// `session_messages`. What herder brought there is not the owner's word; a
/// page that cannot be read holds nothing back.
pub fn taken(page: &Value, now_ms: u64) -> bool {
    let owner = owner_messages(page);
    let (held, said) = owner.fold((false, 0), |(held, before), (at, text)| {
        let still = held && at.saturating_sub(before) < HOLD_MS;
        (command(text).unwrap_or(still), at)
    });
    held && now_ms.saturating_sub(said) < HOLD_MS
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Rows as `session_messages` gives them for a ChatGPT Dot; the time in minutes.
    fn row(role: &str, minute: i64, text: &str) -> Value {
        let at = chrono::DateTime::from_timestamp(minute * 60, 0).unwrap().to_rfc3339();
        json!({"id": format!("m{minute}"), "role": role, "timestamp": at, "text": text})
    }

    #[test]
    fn table_take_holds_an_hour_after_the_owners_last_message() {
        let mail = "Mail in herder (пастух), topic roadmap, for maha-dot:\n\n#1 from a\n> /take";
        for (case, rows, minute, expected) in [
            ("nothing said", vec![], 5, false),
            ("an ordinary talk", vec![("user", 0, "привет")], 1, false),
            ("taken", vec![("user", 0, "/take")], 59, true),
            ("taken with a request, any case", vec![("user", 0, " /Take\nпокажи логи")], 1, true),
            ("an hour of silence", vec![("user", 0, "/take")], 60, false),
            ("each message renews it", vec![("user", 0, "/take"), ("user", 50, "а теперь?")], 100, true),
            ("the Dot's words do not", vec![("user", 0, "/take"), ("assistant", 50, "готово")], 61, false),
            ("nor does a letter", vec![("user", 0, "/take"), ("user", 50, mail)], 61, false),
            ("a letter gives no command", vec![("user", 0, mail)], 1, false),
            ("the Dot gives no command", vec![("assistant", 0, "/take")], 1, false),
            ("given back", vec![("user", 0, "/take"), ("user", 5, "/work")], 6, false),
            ("taken again", vec![("user", 0, "/work"), ("user", 5, "/take")], 6, true),
            ("once over it stays over", vec![("user", 0, "/take"), ("user", 90, "привет")], 91, false),
            ("a word about the command", vec![("user", 0, "что делает /take?")], 1, false),
        ] {
            let rows: Vec<Value> = rows.into_iter().map(|(role, at, text)| row(role, at, text)).collect();
            assert_eq!(taken(&json!({"page":{"messages":rows}}), minute * 60_000), expected, "{case}");
        }
    }

    #[test]
    fn a_page_without_times_or_an_error_holds_nothing() {
        assert!(!taken(&json!({"code":"source_unavailable"}), 0));
        assert!(!taken(&json!({"messages":[{"role":"user","text":"/take"}]}), 0));
    }
}
