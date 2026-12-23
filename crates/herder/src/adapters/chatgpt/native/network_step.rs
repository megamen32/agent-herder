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
/// hidden or frozen, still has it); for a new chat (`nothing_observed`) the chat itself, proved by its first message.
pub(super) async fn acknowledged(reader: &mut ChatGptReader, chat: Option<&str>, feed: &mut Feed, nothing_observed: bool, text: &str, before: &[String]) -> Option<(String, String)> {
    if let Some(chat) = chat {
        return reader.accepted_prompt_id(chat, text, feed.clicked_ms()).await.map(|message| (chat.to_owned(), message));
    }
    if nothing_observed { bound(reader, feed, text, before, std::time::Instant::now()).await } else { None }
}

/// One look: read the new events and, when exactly one new chat started at our click, prove it by
/// its first message. `None` means "not yet" (no event, ambiguous, proof unreadable or different).
pub(super) async fn bound<S: Source>(
    source: &mut S, feed: &mut Feed, text: &str, before: &[String], now: Instant,
) -> Option<(String, String)> {
    let (items, next) = source.events(feed.cursor).await?;
    feed.cursor = next;
    feed.events.extend(network_events::parse_all(&items));
    let Pick::One(chat) = network_events::chat_of_click(&feed.events, feed.clicked_ms, before) else { return None };
    if feed.last_proof.is_some_and(|at| now.duration_since(at) < PROOF_EVERY) {
        return None;
    }
    feed.last_proof = Some(now);
    let (message, said) = source.first_user(&chat).await?;
    (network_events::normalize(&said) == network_events::normalize(text)).then_some((chat, message))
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
                got.push(bound(&mut source, &mut feed, "hello", &[], at(look)).await.is_some());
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
            let _ = bound(&mut source, &mut feed, "hello", &[], t0 + Duration::from_secs(seconds)).await;
        }
        assert_eq!(source.proofs, 2, "the first look and the one after ten seconds");
    }

    #[tokio::test]
    async fn a_chat_the_attempt_knew_is_never_bound() {
        let mut source = fake(vec![vec![conv(CHAT, 10_100)]], Some("hello"));
        let mut feed = Feed::new(10_000);
        assert!(bound(&mut source, &mut feed, "hello", &[CHAT.to_owned()], Instant::now()).await.is_none());
        assert_eq!(source.proofs, 0);
    }
}
