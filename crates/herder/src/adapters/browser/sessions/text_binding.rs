//! Binding an unbound first send to its chat by what the chat says. The sending tab sometimes
//! never shows the new chat's address (background tab, load, parallel creates), yet the chat
//! exists and holds our first message. This finds it among the conversations the attempt did not
//! know before its click: exactly one whose first user message is the text we sent.
use crate::adapters::chatgpt::{ChatGptReadError, ChatGptReader, Role};

/// Fresh conversations looked at per attempt; each costs one read.
pub(super) const MAX_CANDIDATES: usize = 4;

/// A draft is searched for by text at most this often: each try costs a list read and up to
/// `MAX_CANDIDATES` chat reads against a site that answers our requests with 429.
pub(super) const RETRY_EVERY_MS: u64 = 30_000;
const TRACKED: usize = 256;

/// Whether the draft is due for another look; the first look is always due.
pub(super) fn due(last_ms: Option<u64>, now_ms: u64) -> bool {
    last_ms.is_none_or(|last| now_ms.saturating_sub(last) >= RETRY_EVERY_MS)
}

/// Record a look at `key` and say whether this call may search. Process-wide, bounded.
pub(super) fn may_search(key: &str, now_ms: u64) -> bool {
    use std::{collections::HashMap, sync::{Mutex, OnceLock}};
    static LAST: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    let Ok(mut last) = LAST.get_or_init(Default::default).lock() else { return true };
    if !due(last.get(key).copied(), now_ms) {
        return false;
    }
    if last.len() >= TRACKED {
        last.retain(|_, at| now_ms.saturating_sub(*at) < RETRY_EVERY_MS);
    }
    last.insert(key.to_owned(), now_ms);
    true
}

pub(super) use crate::adapters::chatgpt::network_events::normalize;

/// The newest listed conversations the attempt did not know before it clicked.
pub(super) fn fresh(listed: &[String], boundary: &[String]) -> Vec<String> {
    listed.iter().filter(|id| !boundary.contains(id)).take(MAX_CANDIDATES).cloned().collect()
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Pick {
    One { route: String, message: String },
    Nothing,
    /// Two chats open with the same text: asking is the owner's call, never a guess.
    Ambiguous,
}

/// `found` is a fresh chat with its first user message `(message id, text)`, when it could be read.
pub(super) fn pick(found: &[(String, Option<(String, String)>)], text: &str) -> Pick {
    let wanted = normalize(text);
    let mut hits = found
        .iter()
        .filter_map(|(route, first)| first.as_ref().filter(|(_, said)| normalize(said) == wanted).map(|(message, _)| (route, message)));
    match (hits.next(), hits.next()) {
        (Some((route, message)), None) => Pick::One { route: route.clone(), message: message.clone() },
        (Some(_), Some(_)) => Pick::Ambiguous,
        (None, _) => Pick::Nothing,
    }
}

/// What the finder needs from a page: recent conversation ids and a chat's first user message.
pub(super) trait Listing {
    async fn recent(&mut self) -> Option<Vec<String>>;
    async fn first_user(&mut self, id: &str) -> Option<(String, String)>;
}

pub(super) async fn find<L: Listing>(page: &mut L, boundary: &[String], text: &str) -> Pick {
    let Some(listed) = page.recent().await else { return Pick::Nothing };
    let mut found = Vec::new();
    for id in fresh(&listed, boundary) {
        let first = page.first_user(&id).await;
        found.push((id, first));
    }
    pick(&found, text)
}

/// The first accepted prompt of the chat a tab shows: `{id, text}` as a JSON string, or null. The text is compared whole, so
/// the cut must stay well above the longest message (the page draws a link's address twice and adds the label of a button).
pub(super) const FIRST_PROMPT: &str = "/* herder.first-prompt */ (()=>{const n=document.querySelector('main [data-accepted-prompt-id]');return n?JSON.stringify({id:n.getAttribute('data-accepted-prompt-id'),text:(n.innerText||'').trim().slice(0,65536)}):null})()";

/// Pure: `(tab id, chat id)` of the chats the profile's tabs show, newest tab first, one tab per chat.
pub(super) fn chat_tabs(listing: &serde_json::Value, browser: Option<&str>) -> Vec<(u64, String)> {
    if listing["browserId"].as_str().is_some_and(|b| Some(b) != browser) {
        return Vec::new();
    }
    let mut tabs: Vec<(u64, String)> = listing["tabs"].as_array().into_iter().flatten().filter_map(|tab| {
        let id = tab["tabId"].as_u64().or_else(|| tab["id"].as_u64())?;
        let route = tab["url"].as_str()?.strip_prefix("https://chatgpt.com/c/")?;
        (route.len() == 36 && route.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit())).then(|| (id, route.to_owned()))
    }).collect();
    tabs.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen = Vec::new();
    tabs.retain(|(_, route)| if seen.contains(route) { false } else { seen.push(route.clone()); true });
    tabs
}

/// Pure: the tabs of this browser on `remote` (a chat or a Dot): free ones before leased ones, the newest first.
pub(super) fn tabs_on(listing: &serde_json::Value, browser: Option<&str>, remote: &str) -> Vec<u64> {
    if listing["browserId"].as_str().is_some_and(|b| Some(b) != browser) {
        return Vec::new();
    }
    let id = |tab: &serde_json::Value| tab["tabId"].as_u64().or_else(|| tab["id"].as_u64());
    let leased = |tab: u64| listing["leases"].as_array().into_iter().flatten().any(|lease| lease["tabId"].as_u64() == Some(tab));
    let mut tabs: Vec<(bool, u64)> = listing["tabs"].as_array().into_iter().flatten().filter_map(|tab| {
        let path = tab["url"].as_str()?.strip_prefix("https://chatgpt.com")?;
        let shown = crate::adapters::chatgpt::dots::remote_of_path(path)?;
        (shown == remote).then(|| id(tab)).flatten().map(|id| (tab["leased"].as_bool().unwrap_or(false) || leased(id), id))
    }).collect();
    tabs.sort_by_key(|(leased, id)| (*leased, std::cmp::Reverse(*id)));
    tabs.into_iter().map(|(_, id)| id).collect()
}

/// Pure: `(message id, text)` out of the page's answer to `FIRST_PROMPT`.
pub(super) fn first_prompt(answer: &serde_json::Value) -> Option<(String, String)> {
    let parsed: serde_json::Value = serde_json::from_str(answer.as_str()?).ok()?;
    let (id, text) = (parsed["id"].as_str()?, parsed["text"].as_str()?);
    (!id.is_empty() && !text.is_empty()).then(|| (id.to_owned(), text.to_owned()))
}

/// The conversations our own tabs show, read from the page they have already loaded: no request to the site.
pub(super) struct Tabs<'a> {
    config: &'a super::Config,
    tab_of: std::collections::HashMap<String, u64>,
}

impl<'a> Tabs<'a> {
    pub(super) fn new(config: &'a super::Config) -> Self {
        Self { config, tab_of: Default::default() }
    }
}

impl Listing for Tabs<'_> {
    async fn recent(&mut self) -> Option<Vec<String>> {
        let listing = super::super::tab_open::list_tabs(self.config).await.ok()?;
        let tabs = chat_tabs(&listing, self.config.browser_id.as_deref());
        self.tab_of = tabs.iter().map(|(tab, route)| (route.clone(), *tab)).collect();
        Some(tabs.into_iter().map(|(_, route)| route).collect())
    }
    async fn first_user(&mut self, id: &str) -> Option<(String, String)> {
        let tab = *self.tab_of.get(id)?;
        let mut page = super::Page::attach(self.config, &format!("bezbrowser-tab-{tab}")).await.ok()?;
        let answer = page.connection().evaluate(FIRST_PROMPT).await.ok();
        page.release().await;
        first_prompt(&answer?)
    }
}

pub(super) struct Reader<'a>(pub &'a mut ChatGptReader);

impl Listing for Reader<'_> {
    async fn recent(&mut self) -> Option<Vec<String>> {
        self.0.list_native_ids(20).await.ok()
    }
    async fn first_user(&mut self, id: &str) -> Option<(String, String)> {
        let rows: Result<_, ChatGptReadError> = self.0.read_conversation(id).await;
        rows.ok()?.into_iter().find(|m| m.role == Role::User).map(|m| (m.id, m.text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|i| i.to_string()).collect()
    }

    #[test]
    fn the_first_prompt_of_a_tab_is_read_whole_up_to_the_longest_message() {
        let cut: usize = FIRST_PROMPT.split(".slice(0,").nth(1).unwrap().split(')').next().unwrap().parse().unwrap();
        assert!(cut >= 2 * crate::domain::attachment::BROWSER_MESSAGE_UNITS, "{cut}");
    }

    #[test]
    fn table_tabs_become_chat_tabs_newest_first() {
        let route = |c: char| c.to_string().repeat(8) + "-1111-4111-8111-111111111111";
        let listing = serde_json::json!({"browserId":"b","tabs":[
            {"tabId":5,"url":format!("https://chatgpt.com/c/{}", route('a'))},
            {"tabId":9,"url":format!("https://chatgpt.com/c/{}", route('b'))},
            {"tabId":7,"url":"https://chatgpt.com/"},
            {"tabId":8,"url":format!("https://chatgpt.com/c/{}", route('b'))},
            {"tabId":3,"url":"https://chatgpt.com/c/not-an-id"},
            {"tabId":2,"url":"https://example.org/c/x"},
        ]});
        assert_eq!(chat_tabs(&listing, Some("b")), vec![(9, route('b')), (5, route('a'))]);
        assert!(chat_tabs(&listing, Some("other")).is_empty());
    }

    #[test]
    fn table_tabs_on_a_chat_or_a_dot_come_free_first_then_newest() {
        let (user, dot) = ("a".repeat(64), "b".repeat(32));
        let (chat, room) = ("aaaaaaaa-1111-4111-8111-111111111111", format!("dot_{user}_{dot}"));
        let (chat_url, room_url) = (format!("https://chatgpt.com/c/{chat}"), format!("https://chatgpt.com/dots/{user}~{dot}"));
        let listing = serde_json::json!({"browserId":"b","leases":[{"tabId":9}],"tabs":[
            {"tabId":3,"url":room_url}, {"tabId":5,"url":room_url}, {"tabId":9,"url":room_url},
            {"tabId":8,"url":room_url,"leased":true}, {"tabId":7,"url":chat_url}, {"tabId":6,"url":"https://chatgpt.com/"},
            {"tabId":4,"url":format!("https://example.org/dots/{user}~{dot}")},
        ]});
        for (browser, remote, expected) in [
            ("b", room.as_str(), vec![5, 3, 9, 8]),
            ("b", chat, vec![7]),
            ("b", "bbbbbbbb-1111-4111-8111-111111111111", vec![]),
            ("other", room.as_str(), vec![]),
        ] {
            assert_eq!(tabs_on(&listing, Some(browser), remote), expected, "{browser} {remote}");
        }
    }

    #[test]
    fn table_the_first_prompt_answer() {
        use serde_json::json;
        for (answer, expected) in [
            (json!(r#"{"id":"m1","text":"hi"}"#), Some(("m1", "hi"))),
            (json!(r#"{"id":"","text":"hi"}"#), None),
            (json!(r#"{"id":"m1","text":""}"#), None),
            (json!(null), None),
            (json!("junk"), None),
            (json!({"id":"m1","text":"hi"}), None),
        ] {
            assert_eq!(first_prompt(&answer), expected.map(|(a, b)| (a.to_owned(), b.to_owned())), "{answer}");
        }
    }

    #[test]
    fn table_a_draft_is_searched_at_most_every_thirty_seconds() {
        for (last, now, expected) in [
            (None, 0, true),
            (Some(1_000), 1_000, false),
            (Some(1_000), 30_999, false),
            (Some(1_000), 31_000, true),
            (Some(50_000), 1_000, false),
        ] {
            assert_eq!(due(last, now), expected, "{last:?} {now}");
        }
        assert!(may_search("draft:retry-test", 100_000));
        assert!(!may_search("draft:retry-test", 100_001));
        assert!(may_search("draft:retry-test", 100_000 + RETRY_EVERY_MS));
    }

    #[test]
    fn table_fresh_skips_what_the_attempt_knew_and_caps_the_reads() {
        for (listed, boundary, expected) in [
            (vec!["c", "b", "a"], vec!["a"], vec!["c", "b"]),
            (vec!["c", "b", "a"], vec![], vec!["c", "b", "a"]),
            (vec!["a"], vec!["a"], vec![]),
            (vec!["9", "8", "7", "6", "5", "4"], vec!["5"], vec!["9", "8", "7", "6"]),
        ] {
            assert_eq!(fresh(&s(&listed), &s(&boundary)), s(&expected), "{listed:?} {boundary:?}");
        }
    }

    #[test]
    fn table_pick_wants_exactly_one_chat_that_opens_with_our_text() {
        let chat = |route: &str, said: Option<&str>| (route.to_string(), said.map(|t| ("m-".to_string() + route, t.to_string())));
        for (found, expected) in [
            (vec![chat("a", Some("hello  there\n"))], Pick::One { route: "a".into(), message: "m-a".into() }),
            (vec![chat("a", Some("other")), chat("b", Some("hello there"))], Pick::One { route: "b".into(), message: "m-b".into() }),
            (vec![chat("a", Some("other")), chat("b", None)], Pick::Nothing),
            (vec![chat("a", Some("hello there")), chat("b", None)], Pick::Nothing),
            (vec![chat("a", None), chat("b", Some("hello there"))], Pick::Nothing),
            (vec![chat("a", Some("hello there")), chat("b", None), chat("c", Some("hello there"))], Pick::Ambiguous),
            (vec![], Pick::Nothing),
            (vec![chat("a", Some("hello there")), chat("b", Some("hello there"))], Pick::Ambiguous),
        ] {
            assert_eq!(pick(&found, "hello there"), expected, "{found:?}");
        }
    }

    struct Fake {
        listed: Option<Vec<String>>,
        chats: Vec<(&'static str, &'static str)>,
        reads: usize,
    }

    impl Listing for Fake {
        async fn recent(&mut self) -> Option<Vec<String>> {
            self.listed.clone()
        }
        async fn first_user(&mut self, id: &str) -> Option<(String, String)> {
            self.reads += 1;
            self.chats.iter().find(|(chat, _)| *chat == id).map(|(chat, said)| (format!("m-{chat}"), said.to_string()))
        }
    }

    /// The boundary: the sending tab never showed the chat's address, but the chat is in the page's list.
    #[tokio::test]
    async fn a_created_chat_is_found_by_its_text_among_the_new_conversations() {
        let marker = "проверка create A rc2-4711";
        let mut page = Fake {
            listed: Some(s(&["new-2", "new-1", "old"])),
            chats: vec![("new-2", "чужой запрос"), ("new-1", marker), ("old", marker)],
            reads: 0,
        };
        assert_eq!(find(&mut page, &s(&["old"]), marker).await, Pick::One { route: "new-1".into(), message: "m-new-1".into() });
        // The old chat that happens to say the same thing is never read.
        assert_eq!(page.reads, 2);
        let mut unreadable = Fake { listed: None, chats: vec![], reads: 0 };
        assert_eq!(find(&mut unreadable, &[], marker).await, Pick::Nothing);
        let mut incomplete = Fake { listed: Some(s(&["a", "b"])), chats: vec![("a", marker)], reads: 0 };
        assert_eq!(find(&mut incomplete, &[], marker).await, Pick::Nothing);
        assert_eq!(incomplete.reads, 2);
        let mut twice = Fake { listed: Some(s(&["a", "b"])), chats: vec![("a", marker), ("b", marker)], reads: 0 };
        assert_eq!(find(&mut twice, &[], marker).await, Pick::Ambiguous);
    }
}
