//! The first-send receipt from the page's own answer stream. While the sending tab has not shown the
//! new chat's address (a slow first answer, a background tab), the MAIN-world network script names
//! the chat as soon as the stream does. The chat is then proved by its first user message, never
//! taken on the event alone, and the receipt returns the chat and that message.
use super::super::network_events::{self, Event, Pick};
use super::super::{ChatGptReader, Role};
use serde_json::Value;
use std::time::{Duration, Instant};

/// A chat is read for proof at most this often: the read is a request of ours.
const PROOF_EVERY: Duration = Duration::from_secs(10);

pub(super) struct Feed {
    cursor: u64,
    events: Vec<Event>,
    clicked_ms: u64,
    last_proof: Option<Instant>,
}

impl Feed {
    pub(super) fn new(clicked_ms: u64) -> Self {
        Self { cursor: 0, events: Vec::new(), clicked_ms, last_proof: None }
    }
}

/// What the receipt needs from the page.
pub(super) trait Source {
    async fn events(&mut self, since: u64) -> Option<(Vec<Value>, u64)>;
    /// The chat's first user message `(message id, text)`.
    async fn first_user(&mut self, chat: &str) -> Option<(String, String)>;
}

impl Source for ChatGptReader {
    async fn events(&mut self, since: u64) -> Option<(Vec<Value>, u64)> {
        self.cdp.network_events(since).await
    }
    async fn first_user(&mut self, chat: &str) -> Option<(String, String)> {
        let rows = self.read_conversation(chat).await.ok()?;
        rows.into_iter().find(|m| m.role == Role::User).map(|m| (m.id, m.text))
    }
}

impl Feed {
    pub(super) fn clicked_ms(&self) -> u64 {
        self.clicked_ms
    }
}

/// What the stream says of a send, one look: for a known chat the id the page gave the prompt (a tab whose page lags,
/// hidden or frozen, still has it); for a new chat, the chat itself, proved by its first message.
pub(super) async fn acknowledged(reader: &mut ChatGptReader, chat: Option<&str>, feed: &mut Feed, observed: Option<&str>, text: &str, before: &[String]) -> Option<(String, String)> {
    if let Some(chat) = chat {
        return reader.accepted_prompt_id(chat, text, feed.clicked_ms()).await.map(|message| (chat.to_owned(), message));
    }
    bound(reader, feed, observed, text, before, Instant::now()).await
}

fn receipt_route(events: &[Event], clicked_ms: u64, before: &[String], observed: Option<&str>) -> Option<String> {
    // A provisional route in the tab does not prove the prompt, but the stream must agree with it.
    match network_events::chat_of_click(events, clicked_ms, before) {
        Pick::One(chat) if observed.is_none_or(|route| route == chat) => Some(chat),
        _ => None,
    }
}

/// One look: read the new events and, when exactly one new chat started at our click, prove it by
/// its first message. `None` means "not yet" (no event, ambiguous, proof unreadable or different).
pub(super) async fn bound<S: Source>(
    source: &mut S, feed: &mut Feed, observed: Option<&str>, text: &str, before: &[String], now: Instant,
) -> Option<(String, String)> {
    let (items, next) = source.events(feed.cursor).await?;
    feed.cursor = next;
    feed.events.extend(network_events::parse_all(&items));
    let chat = receipt_route(&feed.events, feed.clicked_ms, before, observed)?;
    // The page named the prompt itself (the id it gave it): the chat is proved without a read of ours. One prompt in the chat since
    // our click is ours whatever the editor made of the text (a table, HTML, emoji, maths...): the text is only a warning.
    if let Some((message, differs)) = network_events::ours_among(&feed.events, &chat, text) {
        if differs { crate::adapters::chatgpt::diag_emit("chatgpt receipt accepted from the only prompt of the new chat: its text is not the text sent"); }
        return Some((chat, message));
    }
    if feed.last_proof.is_some_and(|at| now.duration_since(at) < PROOF_EVERY) {
        return None;
    }
    feed.last_proof = Some(now);
    let (message, said) = source.first_user(&chat).await?;
    network_events::same_text(&said, text).then_some((chat, message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CHAT: &str = "6b26a218-9318-83eb-be97-1b9b22e4ae43";
    const OTHER: &str = "6b269f83-c9c8-83ed-9be5-7be28e3ad169";

    struct Fake {
        /// Event batches handed out one per call.
        batches: Vec<Vec<Value>>,
        said: Option<(String, String)>,
        proofs: usize,
        calls: u64,
    }

    impl Source for Fake {
        async fn events(&mut self, since: u64) -> Option<(Vec<Value>, u64)> {
            let batch = self.batches.get(self.calls as usize).cloned().unwrap_or_default();
            self.calls += 1;
            Some((batch, since + 1))
        }
        async fn first_user(&mut self, _: &str) -> Option<(String, String)> {
            self.proofs += 1;
            self.said.clone()
        }
    }

    fn conv(id: &str, at: u64) -> Value {
        json!({"name": "conversation", "data": {"conversationId": id, "startedAt": at}})
    }

    fn fake(batches: Vec<Vec<Value>>, said: Option<&str>) -> Fake {
        Fake { batches, said: said.map(|t| ("msg-1".to_owned(), t.to_owned())), proofs: 0, calls: 0 }
    }

    /// The order of events against the receipt's looks: early, late, repeated, someone else's, wrong text.
    #[tokio::test]
    async fn table_the_receipt_follows_the_event_order() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        // (name, batches, text said by the chat, looks (seconds), expected result per look)
        let cases: Vec<(&str, Vec<Vec<Value>>, Option<&str>, Vec<u64>, Vec<bool>)> = vec![
            ("event already there", vec![vec![conv(CHAT, 10_100)]], Some("hello"), vec![0], vec![true]),
            ("event arrives later", vec![vec![], vec![], vec![conv(CHAT, 10_200)]], Some("hello"), vec![0, 1, 2], vec![false, false, true]),
            ("duplicate events, one chat", vec![vec![conv(CHAT, 10_100), conv(CHAT, 10_100)]], Some("hello"), vec![0], vec![true]),
            ("another chat started long before", vec![vec![conv(OTHER, 1_000)]], Some("hello"), vec![0], vec![false]),
            ("two new chats: never a guess", vec![vec![conv(CHAT, 10_100), conv(OTHER, 10_150)]], Some("hello"), vec![0], vec![false]),
            ("the chat says something else", vec![vec![conv(CHAT, 10_100)]], Some("not ours"), vec![0], vec![false]),
            ("the proof cannot be read", vec![vec![conv(CHAT, 10_100)]], None, vec![0], vec![false]),
            ("whitespace differences", vec![vec![conv(CHAT, 10_100)]], Some("  hello \n"), vec![0], vec![true]),
        ];
        for (name, batches, said, looks, expected) in cases {
            let mut source = fake(batches, said);
            let mut feed = Feed::new(10_000);
            let mut got = Vec::new();
            for look in looks {
                got.push(bound(&mut source, &mut feed, None, "hello", &[], at(look)).await.is_some());
            }
            assert_eq!(got, expected, "{name}");
        }
    }

    #[tokio::test]
    async fn the_proof_is_a_request_of_ours_and_is_not_repeated_within_ten_seconds() {
        let t0 = Instant::now();
        let mut source = fake(vec![vec![conv(CHAT, 10_100)]], Some("different"));
        let mut feed = Feed::new(10_000);
        for seconds in [0, 3, 9, 10, 11] {
            let _ = bound(&mut source, &mut feed, None, "hello", &[], t0 + Duration::from_secs(seconds)).await;
        }
        assert_eq!(source.proofs, 2, "the first look and the one after ten seconds");
    }

    fn prompt(id: &str, message: &str, part: u64, parts: u64, text: &str) -> Value {
        json!({"name": "prompt", "data": {"conversationId": id, "messageId": message, "part": part, "parts": parts, "text": text}})
    }

    /// 25.12 (chat 6b2daace): the prompt was in the ring a second after the click while the receipt polled forty times.
    #[tokio::test]
    async fn the_prompt_event_proves_the_chat_without_any_read() {
        let mut source = fake(vec![vec![conv(CHAT, 10_100), prompt(CHAT, "m-1", 1, 1, "hello")]], None);
        let mut feed = Feed::new(10_000);
        assert_eq!(bound(&mut source, &mut feed, None, "hello", &[], Instant::now()).await, Some((CHAT.to_owned(), "m-1".to_owned())));
        assert_eq!(source.proofs, 0);
        // A late event, in the look after the first one found nothing.
        let mut source = fake(vec![vec![conv(CHAT, 10_100)], vec![prompt(CHAT, "m-2", 1, 2, "hel"), prompt(CHAT, "m-2", 2, 2, "lo")]], None);
        let mut feed = Feed::new(10_000);
        let t0 = Instant::now();
        assert!(bound(&mut source, &mut feed, None, "hello", &[], t0).await.is_none());
        assert_eq!(bound(&mut source, &mut feed, None, "hello", &[], t0 + Duration::from_secs(1)).await, Some((CHAT.to_owned(), "m-2".to_owned())));
    }

    #[test]
    fn provisional_route_must_agree_with_the_unique_receipt_route() {
        let chat = Event::Conversation { id: CHAT.into(), started_at: 10_100 };
        let other = Event::Conversation { id: OTHER.into(), started_at: 10_200 };
        for (events, observed, expected) in [
            (vec![chat.clone()], None, Some(CHAT)),
            (vec![chat.clone()], Some(CHAT), Some(CHAT)),
            (vec![chat.clone()], Some(OTHER), None),
            (vec![chat, other], Some(CHAT), None),
        ] {
            assert_eq!(receipt_route(&events, 10_000, &[], observed).as_deref(), expected);
        }
    }

    #[tokio::test]
    async fn a_provisional_tab_route_still_takes_the_first_page_receipt() {
        let first_look = Instant::now();
        for (observed, expected) in [(None, true), (Some(CHAT), true), (Some(OTHER), false)] {
            let mut source = fake(vec![vec![conv(CHAT, 10_100), prompt(CHAT, "m-1", 1, 1, "hello")]], None);
            let mut feed = Feed::new(10_000);
            let receipt = bound(&mut source, &mut feed, observed, "hello", &[], first_look).await;
            assert_eq!(receipt, expected.then(|| (CHAT.to_owned(), "m-1".to_owned())));
            assert_eq!(source.calls, 1);
            assert_eq!(source.proofs, 0);
        }
    }

    #[tokio::test]
    async fn the_only_prompt_is_ours_whatever_the_editor_made_of_the_text() {
        let mut source = fake(vec![vec![conv(CHAT, 10_100), prompt(CHAT, "m-1", 1, 1, "| a | b |\n|---|---|\n<b>x</b> 😀 $x^2$")]], None);
        let mut feed = Feed::new(10_000);
        assert_eq!(bound(&mut source, &mut feed, None, "hello", &[], Instant::now()).await, Some((CHAT.to_owned(), "m-1".to_owned())));
        assert_eq!(source.proofs, 0);
    }

    #[tokio::test]
    async fn a_missing_part_or_two_foreign_prompts_prove_nothing() {
        for batch in [
            vec![prompt(CHAT, "m-1", 1, 2, "hel")],
            vec![prompt(CHAT, "m-1", 1, 1, "not ours"), prompt(CHAT, "m-2", 1, 1, "nor this")],
        ] {
            let mut source = fake(vec![vec![vec![conv(CHAT, 10_100)], batch].concat()], None);
            let mut feed = Feed::new(10_000);
            assert!(bound(&mut source, &mut feed, None, "hello", &[], Instant::now()).await.is_none());
        }
        // Two prompts: the text decides.
        let mut source = fake(vec![vec![conv(CHAT, 10_100), prompt(CHAT, "m-1", 1, 1, "other"), prompt(CHAT, "m-2", 1, 1, "hello")]], None);
        let mut feed = Feed::new(10_000);
        assert_eq!(bound(&mut source, &mut feed, None, "hello", &[], Instant::now()).await, Some((CHAT.to_owned(), "m-2".to_owned())));
    }

    #[tokio::test]
    async fn a_chat_the_attempt_knew_is_never_bound() {
        let mut source = fake(vec![vec![conv(CHAT, 10_100)]], Some("hello"));
        let mut feed = Feed::new(10_000);
        assert!(bound(&mut source, &mut feed, None, "hello", &[CHAT.to_owned()], Instant::now()).await.is_none());
        assert_eq!(source.proofs, 0);
    }
}
