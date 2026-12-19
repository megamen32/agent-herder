//! Binding an unbound first send to its chat by what the chat says. The sending tab sometimes
//! never shows the new chat's address (background tab, load, parallel creates), yet the chat
//! exists and holds our first message. This finds it among the conversations the attempt did not
//! know before its click: exactly one whose first user message is the text we sent.
use crate::adapters::chatgpt::{ChatGptReadError, ChatGptReader, Role};

/// Fresh conversations looked at per attempt; each costs one read.
pub(super) const MAX_CANDIDATES: usize = 4;

/// Whitespace-insensitive form of a message, as the page may re-wrap what we typed.
pub(super) fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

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
        let mut twice = Fake { listed: Some(s(&["a", "b"])), chats: vec![("a", marker), ("b", marker)], reads: 0 };
        assert_eq!(find(&mut twice, &[], marker).await, Pick::Ambiguous);
    }
}
