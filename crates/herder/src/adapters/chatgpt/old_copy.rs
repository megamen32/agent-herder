//! A page whose own data stopped at an older turn, while it already draws a newer one (live 24.12: the request of the
//! page failed, the site answered the chat all the same). The minute sweep of the autopilot reads those data, saw nothing
//! new and gave the run up after half an hour. Loaded again, the page has the turn in its data.
use super::{ChatGptReadError, ChatGptReader, NormalizedMessage, Role, answer_events::PagePrompt, passive::ConversationSnapshot};
use std::{collections::HashMap, sync::Mutex, time::Duration};

/// A turn that started less than this ago may still run: its data come with its end.
const YOUNG_MS: u64 = 60_000;
const AGAIN_MS: u64 = 120_000;
const LOADS: u8 = 3;
/// Pauses before each look after the load.
const LOOKS_MS: [u64; 4] = [1_000, 1_500, 2_500, 4_000];

/// The status of the last message when its turn has no final answer and the page does not work on it.
pub(crate) const BROKE_OFF: &str = "herder_broke_off";

/// Pure: whether the last message leaves its turn open: it is the prompt, or an answer that is not the final one.
fn turn_open(rows: &[NormalizedMessage]) -> bool {
    rows.last().is_some_and(|last| last.role == Role::User || last.end_turn != Some(true) || last.completion_status.as_deref() != Some("finished_successfully"))
}

/// Pure: the prompt of the last turn the page draws with an answer, when the rows of its data do not have it.
pub(super) fn missing_turn(rows: &[NormalizedMessage], page: &[PagePrompt]) -> Option<String> {
    page.last().filter(|last| !last.answers.is_empty() && !rows.iter().any(|row| row.id == last.id)).map(|last| last.id.clone())
}

/// What is known of a missing turn: when it was seen first, and the loads made for it.
#[derive(Debug, Clone, PartialEq)]
struct Seen { prompt: String, first_ms: u64, loads: u8, last_ms: u64 }

/// Pure: whether the page is loaded again now. `turn` is the word of the page's script about the chat and its time.
fn load_due(turn: Option<(&str, u64)>, seen: &Seen, now_ms: u64) -> bool {
    let over = match turn {
        Some(("running", at)) => now_ms.saturating_sub(at) >= YOUNG_MS,
        Some(_) => true,
        None => now_ms.saturating_sub(seen.first_ms) >= YOUNG_MS,
    };
    over && (seen.loads == 0 || seen.loads < LOADS && now_ms.saturating_sub(seen.last_ms) >= AGAIN_MS)
}

static SEEN: Mutex<Option<HashMap<String, Seen>>> = Mutex::new(None);

/// Books a load of the page of `chat` for the missing turn of `prompt` when one is due.
fn book(chat: &str, prompt: &str, turn: Option<(&str, u64)>, now_ms: u64) -> bool {
    let mut seen = SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let map = seen.get_or_insert_with(HashMap::new);
    let known = map.get(chat).filter(|known| known.prompt == prompt).cloned();
    let mut entry = known.unwrap_or_else(|| Seen { prompt: prompt.to_owned(), first_ms: now_ms, loads: 0, last_ms: 0 });
    let due = load_due(turn, &entry, now_ms);
    if due { entry.loads += 1; entry.last_ms = now_ms; }
    map.insert(chat.to_owned(), entry);
    due
}

impl ChatGptReader {
    /// The conversation for the sweep. A page that draws a finished turn its data do not have is loaded once more; never
    /// while it writes, or while somebody's text is in its box. The first reading stands when that does not help.
    pub(super) async fn current_snapshot(&mut self, chat: &str) -> Result<ConversationSnapshot, ChatGptReadError> {
        let (mut first, _, missing) = match self.snapshot_page(chat, false, false).await {
            Ok(read) => read,
            Err(error) => {
                // The next sweep reads what the page loads now.
                if super::open_again::may_be_unopened(&error) { self.sweep_open_again(chat).await; }
                return Err(error);
            }
        };
        Self::opened(chat);
        let Some(prompt) = missing else {
            // The data of a turn that broke off look like those of one that still runs: only the page tells them apart.
            if turn_open(&first.messages) && self.cdp.idle().await && let Some(last) = first.messages.last_mut() {
                last.completion_status = Some(BROKE_OFF.into());
            }
            return Ok(first);
        };
        let items = self.cdp.ring_events(chat).await.unwrap_or_default();
        let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
        if !self.cdp.calm().await || !book(chat, &prompt, super::network_events::turn_at(&items, chat), now) {
            return Ok(first);
        }
        if !self.reload_page("sweep: data lack the turn the page shows").await {
            return Ok(first);
        }
        for pause in LOOKS_MS {
            tokio::time::sleep(Duration::from_millis(pause)).await;
            if let Ok((again, _, None)) = self.snapshot_page(chat, false, false).await
                && again.messages.iter().any(|row| row.id == prompt)
            {
                super::diag_emit("chatgpt chat loaded again for the sweep: its data lacked the turn it showed");
                return Ok(again);
            }
        }
        super::diag_emit("chatgpt chat loaded again for the sweep: the turn is still not in its data");
        Ok(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str) -> NormalizedMessage {
        NormalizedMessage { question: None, id: id.into(), role: Role::User, text: id.into(), attachments: vec![], create_time: None, model: None, phase: None, completion_status: None, end_turn: None, tools: None, effort: None }
    }

    #[test]
    fn table_a_turn_is_open_until_its_last_message_is_the_final_answer() {
        let last = |role, status: Option<&str>, end_turn| NormalizedMessage { role, completion_status: status.map(str::to_owned), end_turn, ..row("m") };
        for (name, rows, expected) in [
            ("no messages", vec![], false),
            ("the prompt", vec![last(Role::User, None, None)], true),
            ("a sentence without an end", vec![last(Role::Assistant, None, None)], true),
            ("a note between two calls", vec![last(Role::Assistant, Some("finished_successfully"), Some(false))], true),
            ("an answer that failed", vec![last(Role::Assistant, Some("finished_error"), Some(true))], true),
            ("the final answer", vec![last(Role::User, None, None), last(Role::Assistant, Some("finished_successfully"), Some(true))], false),
        ] {
            assert_eq!(turn_open(&rows), expected, "{name}");
        }
    }

    #[test]
    fn table_a_turn_the_page_draws_and_its_data_lack_is_missing() {
        let drawn = |id: &str, answers: &[&str]| PagePrompt { id: id.into(), text: id.into(), answers: answers.iter().map(|id| id.to_string()).collect() };
        for (name, page, expected) in [
            ("the data have it", vec![drawn("p1", &["a1"])], None),
            ("a newer one with its answer", vec![drawn("p1", &["a1"]), drawn("p2", &["a2"])], Some("p2")),
            ("a newer one without an answer yet", vec![drawn("p1", &["a1"]), drawn("p2", &[])], None),
            ("the page cannot be looked at", vec![], None),
        ] {
            assert_eq!(missing_turn(&[row("p1"), row("a1")], &page).as_deref(), expected, "{name}");
        }
    }

    #[test]
    fn table_the_page_is_loaded_again_only_when_the_turn_is_over_and_not_too_often() {
        let seen = |first_ms: u64, loads: u8, last_ms: u64| Seen { prompt: "p".into(), first_ms, loads, last_ms };
        let now = 1_000_000;
        for (name, turn, seen, expected) in [
            ("the script says it ended", Some(("ended", now)), seen(now, 0, 0), true),
            ("ended by a guess", Some(("ended_guess", now)), seen(now, 0, 0), true),
            ("it just started", Some(("running", now - YOUNG_MS + 1)), seen(now, 0, 0), false),
            ("its end was lost", Some(("running", now - YOUNG_MS)), seen(now, 0, 0), true),
            ("the script is silent, seen just now", None, seen(now, 0, 0), false),
            ("the script is silent, seen a minute ago", None, seen(now - YOUNG_MS, 0, 0), true),
            ("loaded a moment ago", Some(("ended", now)), seen(0, 1, now - AGAIN_MS + 1), false),
            ("loaded a while ago", Some(("ended", now)), seen(0, 1, now - AGAIN_MS), true),
            ("it never helped", Some(("ended", now)), seen(0, LOADS, 0), false),
        ] {
            assert_eq!(load_due(turn, &seen, now), expected, "{name}");
        }
    }

    #[test]
    fn a_load_is_booked_once_per_turn_and_the_next_turn_starts_anew() {
        assert!(book("old-copy", "p1", Some(("ended", 5)), 10));
        assert!(!book("old-copy", "p1", Some(("ended", 5)), 20));
        assert!(book("old-copy", "p2", Some(("ended", 25)), 30));
    }
}
