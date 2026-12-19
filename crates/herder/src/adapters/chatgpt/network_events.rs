//! Events of the bezbrowser MAIN-world page script `assets/chatgpt-network.js`, which reads a clone of
//! the page's own answer stream: `conversation {conversationId, startedAt}` as soon as the stream
//! names the chat, `done {conversationId, reason, uncertain?}` when the turn ends, `error {status}`.
//! Pure: the page and the clock are arguments, nothing here makes a request.
use serde_json::Value;

/// Whitespace-insensitive form of a message, as the page may re-wrap what we typed.
pub fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The slack allowed between our click and the page's request, in milliseconds. The clocks are
/// the page's (`Date.now()`) and ours, on one machine.
pub const SLACK_MS: u64 = 5_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The stream named the chat; `started_at` is when the page sent the request.
    Conversation { id: String, started_at: u64 },
    Done { id: Option<String>, reason: String, uncertain: bool },
    Failed { status: Option<u64> },
}

fn valid_id(id: &str) -> bool {
    id.len() == 36 && id.split('-').map(str::len).eq([8, 4, 4, 4, 12]) && id.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// One `browser_script_events` item; `None` for anything this reader does not know.
pub fn parse(item: &Value) -> Option<Event> {
    let data = &item["data"];
    match item["name"].as_str()? {
        "conversation" => Some(Event::Conversation {
            id: data["conversationId"].as_str().filter(|id| valid_id(id))?.to_owned(),
            started_at: data["startedAt"].as_u64()?,
        }),
        "done" => Some(Event::Done {
            id: data["conversationId"].as_str().filter(|id| valid_id(id)).map(str::to_owned),
            reason: data["reason"].as_str()?.chars().filter(|c| !c.is_control()).take(40).collect(),
            uncertain: data["uncertain"].as_bool().unwrap_or(false),
        }),
        "error" => Some(Event::Failed { status: data["status"].as_u64() }),
        _ => None,
    }
}

pub fn parse_all(items: &[Value]) -> Vec<Event> {
    items.iter().filter_map(parse).collect()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Pick {
    One(String),
    Nothing,
    /// Two different chats were started in the window: not a guess to make.
    Ambiguous,
}

/// The chat that our click started: the conversations whose request left at or after the click
/// (less the slack) and that the attempt did not know before it.
pub fn chat_of_click(events: &[Event], clicked_ms: u64, boundary: &[String]) -> Pick {
    let mut found: Vec<&str> = Vec::new();
    for event in events {
        if let Event::Conversation { id, started_at } = event
            && *started_at + SLACK_MS >= clicked_ms
            && !boundary.contains(id)
            && !found.contains(&id.as_str())
        {
            found.push(id);
        }
    }
    match found.as_slice() {
        [] => Pick::Nothing,
        [one] => Pick::One((*one).to_owned()),
        _ => Pick::Ambiguous,
    }
}

/// Whether the turn of `chat` has ended, and whether the page was sure (`uncertain` means no signal
/// for 15 s, so the end is a guess).
pub fn turn_end(events: &[Event], chat: &str) -> Option<bool> {
    events.iter().rev().find_map(|event| match event {
        Event::Done { id: Some(id), uncertain, .. } if id == chat => Some(!uncertain),
        _ => None,
    })
}

/// A 429 (or any failed answer request) seen on the page: the caller backs off its own reads.
pub fn rate_limited(events: &[Event]) -> bool {
    events.iter().any(|event| matches!(event, Event::Failed { status: Some(429) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const A: &str = "6b26a218-9318-83eb-be97-1b9b22e4ae43";
    const B: &str = "6b269f83-c9c8-83ed-9be5-7be28e3ad169";

    fn conv(id: &str, at: u64) -> Event {
        Event::Conversation { id: id.into(), started_at: at }
    }

    #[test]
    fn table_items_become_events() {
        for (item, expected) in [
            (json!({"name": "conversation", "data": {"conversationId": A, "startedAt": 1000}}), Some(conv(A, 1000))),
            (json!({"name": "conversation", "data": {"conversationId": "bad", "startedAt": 1}}), None),
            (json!({"name": "conversation", "data": {"conversationId": A}}), None),
            (json!({"name": "done", "data": {"conversationId": A, "reason": "turn_complete"}}),
                Some(Event::Done { id: Some(A.into()), reason: "turn_complete".into(), uncertain: false })),
            (json!({"name": "done", "data": {"conversationId": A, "reason": "stream_end", "uncertain": true}}),
                Some(Event::Done { id: Some(A.into()), reason: "stream_end".into(), uncertain: true })),
            (json!({"name": "done", "data": {"conversationId": null, "reason": "aborted"}}),
                Some(Event::Done { id: None, reason: "aborted".into(), uncertain: false })),
            (json!({"name": "error", "data": {"status": 429}}), Some(Event::Failed { status: Some(429) })),
            (json!({"name": "error", "data": {"message": "x"}}), Some(Event::Failed { status: None })),
            (json!({"name": "stream_end", "data": {"reason": "aborted"}}), None),
            (json!({"data": {}}), None),
        ] {
            assert_eq!(parse(&item), expected, "{item}");
        }
    }

    #[test]
    fn table_the_chat_of_a_click_by_order_of_events() {
        let known = vec![B.to_owned()];
        for (name, events, clicked, boundary, expected) in [
            ("early event within slack", vec![conv(A, 9_000)], 10_000, vec![], Pick::One(A.into())),
            ("late event", vec![conv(A, 12_000)], 10_000, vec![], Pick::One(A.into())),
            ("older than the slack", vec![conv(A, 1_000)], 10_000, vec![], Pick::Nothing),
            ("duplicate of the same chat", vec![conv(A, 10_500), conv(A, 10_600)], 10_000, vec![], Pick::One(A.into())),
            ("someone else's earlier chat is skipped", vec![conv(B, 10_100), conv(A, 10_900)], 10_000, known.clone(), Pick::One(A.into())),
            ("two new chats", vec![conv(A, 10_100), conv(B, 10_200)], 10_000, vec![], Pick::Ambiguous),
            ("only a known chat", vec![conv(B, 10_100)], 10_000, known, Pick::Nothing),
            ("no events", vec![], 10_000, vec![], Pick::Nothing),
            ("a done is not a start", vec![Event::Done { id: Some(A.into()), reason: "turn_complete".into(), uncertain: false }], 10_000, vec![], Pick::Nothing),
        ] {
            assert_eq!(chat_of_click(&events, clicked, &boundary), expected, "{name}");
        }
    }

    #[test]
    fn table_turn_end_and_rate_limit() {
        let done = |id: &str, uncertain| Event::Done { id: Some(id.into()), reason: "turn_complete".into(), uncertain };
        assert_eq!(turn_end(&[done(A, false)], A), Some(true));
        assert_eq!(turn_end(&[done(A, true)], A), Some(false));
        assert_eq!(turn_end(&[done(B, false)], A), None);
        assert_eq!(turn_end(&[done(A, true), done(A, false)], A), Some(true));
        assert!(rate_limited(&[Event::Failed { status: Some(429) }]));
        assert!(!rate_limited(&[Event::Failed { status: Some(500) }, Event::Failed { status: None }]));
    }
}
