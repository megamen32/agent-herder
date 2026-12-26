//! A page that could not open its chat ("We couldn't open this chat"): the site refused its request, and the page never
//! asks again by itself. Live 25.12.2026 23:25 such a page of a working chat had no editor and no messages for 23
//! minutes: every send was refused, and every read of the sweep failed. Its button "Try again" loaded the chat in 3 s.
use super::{ChatGptReadError, ChatGptReader};
use crate::adapters::browser::Refusal;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Mutex};

/// What the page shows: its path, the box of a chat that is not loaded yet, messages, and for each alert how many buttons
/// stand beside it. Recorded live: `<div><span role="alert">We couldn't open this chat</span><button>Try again</button></div>`.
const ALERTS_JS: &str = r#"const main = document.querySelector('main');
  const alerts = Array.from(main?.querySelectorAll('[role="alert"]') ?? [])
    .map(alert => Array.from(alert.parentElement?.children ?? []).filter(node => node.tagName === 'BUTTON' && !node.disabled));"#;

fn look_js() -> String {
    format!(r#"/* herder.open-again look */ (() => {{ {ALERTS_JS}
  return {{path: location.pathname, pending: !!main?.querySelector('#pending-conversation-input'),
    messages: !!main?.querySelector('[data-accepted-prompt-id],[data-message-author-role]'), buttons: alerts.map(found => found.length)}};
}})()"#)
}

/// Presses the only button beside an alert, as a person would. The page loads the chat by itself, and unlike a reload it
/// keeps what is in the box.
fn press_js() -> String {
    format!("/* herder.open-again press */ (() => {{ {ALERTS_JS}\n  const [button] = alerts.flat(); button?.click(); return !!button; }})()")
}

/// Pure: whether the page of `chat` says that it could not open it. The shape decides, not the words: they are in the
/// language of the account.
fn could_not_open(seen: &Value, chat: &str) -> bool {
    seen["path"].as_str().is_some_and(|path| path.ends_with(&format!("/c/{chat}")))
        && seen["pending"] == true
        && seen["messages"] == false
        && seen["buttons"] == json!([1])
}

/// The sweep presses the button of one chat after a minute, then two, four and so on, half an hour at most: the site
/// refuses because it was asked too much.
const FIRST_MS: u64 = 60_000;
const MAX_DOUBLINGS: u32 = 5;

/// Pure: whether a refused read or baseline may come from a page that could not open its chat: it has no data or no editor.
pub(super) fn may_be_unopened(error: &ChatGptReadError) -> bool {
    matches!(error, ChatGptReadError::InvalidResponse | ChatGptReadError::ComposerPreflight(Refusal::Editor))
}

/// Pure: whether the sweep presses again after `presses` in a row, the last one at `last_ms`.
fn press_due(presses: u32, last_ms: u64, now_ms: u64) -> bool {
    presses == 0 || now_ms.saturating_sub(last_ms) >= FIRST_MS << (presses - 1).min(MAX_DOUBLINGS)
}

static PRESSED: Mutex<Option<HashMap<String, (u32, u64)>>> = Mutex::new(None);

fn pressed<T>(with: impl FnOnce(&mut HashMap<String, (u32, u64)>) -> T) -> T {
    with(PRESSED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_or_insert_with(HashMap::new))
}

impl ChatGptReader {
    /// Presses the button when the page shows it. True when it was pressed: the page now loads the chat.
    pub(super) async fn press_open_again(&mut self, chat: &str, why: &str) -> bool {
        let Ok(seen) = self.cdp.evaluate(&look_js()).await else { return false };
        if !could_not_open(&seen, chat) { return false; }
        let done = self.cdp.evaluate(&press_js()).await.is_ok_and(|value| value == true);
        if done { super::diag_emit(&format!("chatgpt page could not open its chat: asked it to try again ({why})")); }
        done
    }

    /// The same for the minute sweep, which comes back anyway: less and less often while it does not help.
    pub(super) async fn sweep_open_again(&mut self, chat: &str) {
        let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
        if pressed(|map| map.get(chat).is_none_or(|(presses, last)| press_due(*presses, *last, now))) && self.press_open_again(chat, "sweep").await {
            pressed(|map| { let entry = map.entry(chat.to_owned()).or_default(); *entry = (entry.0 + 1, now); });
        }
    }

    /// The chat was read: its row of presses is over.
    pub(super) fn opened(chat: &str) {
        pressed(|map| map.remove(chat));
    }
}

#[test]
fn table_only_a_page_without_data_or_editor_may_be_one_that_could_not_open_its_chat() {
    for (error, expected) in [
        (ChatGptReadError::InvalidResponse, true),
        (ChatGptReadError::ComposerPreflight(Refusal::Editor), true),
        (ChatGptReadError::ComposerPreflight(Refusal::Draft), false),
        (ChatGptReadError::AccountMismatch, false),
        (ChatGptReadError::WrongOrigin, false),
        (ChatGptReadError::ProviderStatus(429), false),
        (ChatGptReadError::RateLimited(1_000), false),
    ] {
        assert_eq!(may_be_unopened(&error), expected, "{error:?}");
    }
}

#[test]
fn table_the_sweep_presses_less_and_less_often() {
    for (presses, waited, expected) in [
        (0, 0, true), (1, 59_999, false), (1, 60_000, true), (2, 119_999, false), (2, 120_000, true), (6, 1_919_999, false), (6, 1_920_000, true), (90, 1_920_000, true),
    ] {
        assert_eq!(press_due(presses, 1_000, 1_000 + waited), expected, "{presses} {waited}");
    }
}

#[test]
fn table_only_a_page_that_says_it_could_not_open_its_chat_gets_its_one_button_pressed() {
    let page = |change: Value| {
        let mut page = json!({"path": "/c/chat", "pending": true, "messages": false, "buttons": [1]});
        for (key, value) in change.as_object().unwrap() { page[key] = value.clone(); }
        page
    };
    for (name, change, expected) in [
        ("the recorded page", json!({}), true),
        ("a chat of a project", json!({"path": "/g/g-p-1/c/chat"}), true),
        ("another chat", json!({"path": "/c/other"}), false),
        ("messages are shown", json!({"messages": true}), false),
        ("the usual box is there", json!({"pending": false}), false),
        ("no alert", json!({"buttons": []}), false),
        ("two alerts", json!({"buttons": [1, 1]}), false),
        ("a choice of buttons", json!({"buttons": [2]}), false),
        ("the button is off", json!({"buttons": [0]}), false),
    ] {
        assert_eq!(could_not_open(&page(change), "chat"), expected, "{name}");
    }
    assert!(!could_not_open(&json!(true), "chat"), "a page that cannot be looked at");
}
