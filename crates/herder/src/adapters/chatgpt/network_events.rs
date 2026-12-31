//! Events of the bezbrowser MAIN-world page script `assets/chatgpt-network.js`, which reads a clone of
//! the page's own answer stream: `conversation {conversationId, startedAt}` as soon as the stream
//! names the chat, `done {conversationId, reason, uncertain?}` when the turn ends, `error {status}`.
//! Pure: the page and the clock are arguments, nothing here makes a request.
use serde_json::Value;

/// Whitespace-insensitive form of a message, as the page may re-wrap what we typed.
pub fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The tokens of a text as the editor of the site may have rewritten it: the characters of markup (`\`, `*`, `` ` ``, `[`, `]`, `(`,
/// `)`, `<`, `>`, `_`, `~`) separate words, whitespace splits (live 25.12: a URL became `[url](url)` and every `*` and `` ` ``
/// got a backslash, so the page's text never equalled ours).
fn soft_tokens(text: &str) -> Vec<String> {
    // A backslash before a punctuation character is the editor's escape (`\&`, `\-`, `\>`): it is no part of the word.
    let mut unescaped = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek().is_some_and(|next| next.is_ascii_punctuation()) { continue; }
        unescaped.push(c);
    }
    let plain: String = unescaped.chars().map(|c| if "\\*`[]()<>_~".contains(c) { ' ' } else { c }).collect();
    plain.split_whitespace().map(str::to_owned).collect()
}

/// A run of words that stands twice in a row is one run: the editor writes a link's address twice (as the text and as the target)
/// and the autolink takes the words after it into both (`url Запущено url Запущено`).
fn collapse_repeats(mut words: Vec<String>) -> Vec<String> {
    'again: loop {
        for run in 1..=8usize {
            let mut at = 0;
            while at + 2 * run <= words.len() {
                if words[at..at + run] == words[at + run..at + 2 * run] {
                    words.drain(at + run..at + 2 * run);
                    continue 'again;
                }
                at += 1;
            }
        }
        return words;
    }
}

/// Pure: the soft form of a text, the words `same_text` compares once the characters of markup are dropped and a run of
/// words that stands twice in a row counts once.
pub fn soft_form(text: &str) -> String {
    collapse_repeats(soft_tokens(text)).join(" ")
}

/// Pure: the text the page shows is the text we sent, however the editor rewrote the markup: equal after the whitespace of
/// both is folded, or, softly, equal word by word once the characters of markup are dropped and a run of words that stands
/// twice in a row counts once. Words added or taken away are a different text (a person typed into the box).
pub fn same_text(ours: &str, theirs: &str) -> bool {
    if normalize(ours) == normalize(theirs) {
        return true;
    }
    let (a, b) = (soft_form(ours), soft_form(theirs));
    !a.is_empty() && a == b
}

/// A text sent and a text the page may show for it, and whether they are the same text by the rule of the live receipt:
/// what `same_text` is held to, and the mark that settles a crashed send over hashes.
#[cfg(test)]
pub(crate) const SAME_TEXT_CASES: [(&str, &str, bool); 8] = [
    ("hello   world", "hello world", true),
    ("a *b* `c`", "a \\*b\\* \\`c\\`", true),
    ("see https://x.y/z now", "see [https://x.y/z](https://x.y/z) now", true),
    ("one two three", "one two three four", false),
    ("one two three", "something else entirely", false),
    ("", "x", false),
    ("*", "`", false),
    ("ответь ГОТОВ", "ответь ГОТОВ и ещё одно слово совсем другое и ещё много лишних слов подряд тут", false),
];

#[cfg(test)]
mod same_text_tests {
    use super::*;

    #[test]
    fn the_text_of_the_lost_receipt_of_25_12_is_the_same_text() {
        let ours = "Итог.\n\n**Коммит:** `cc74937c…`\n\n**PR:** [#1105 — Rejected ZCode adapter updates](https://github.com/megamen32/agent-herder/pull/1105)\n\nЗапущено ожидание CI";
        let theirs = "Итог.\n\n\\*\\*Коммит:\\*\\* \\`cc74937c…\\`\n\n\\*\\*PR:\\*\\* [#1105 — Rejected ZCode adapter updates]\\([https://github.com/megamen32/agent-herder/pull/1105)\n\nЗапущено](https://github.com/megamen32/agent-herder/pull/1105\\)\n\nЗапущено) ожидание CI";
        assert!(same_text(ours, theirs) && same_text(theirs, ours));
    }

    /// 25.12 05:00 live on pro100: the receipt looped 30 times on a prompt the page named a second after the click, because
    /// `x=1\&y=2` (escaped `&`) was not `x=1&y=2`.
    #[test]
    fn the_editor_escapes_of_the_live_paste_check_are_the_same_text() {
        let ours = "Проверка вставки. Ссылка: https://example.com/a_b_c?x=1&y=2 и код `x = 1` и *звёздочки* и **жирный**\n- пункт один\n- пункт два\n\n> цитата\n«кавычки» и \"прямые\" и (скобка после ссылки https://example.org/path), конец.\nОтветь одним словом: ГОТОВ";
        let theirs = "Проверка вставки. Ссылка: [https://example.com/a_b_c?x=1&y=2](https://example.com/a_b_c?x=1\\&y=2) и код \\`x = 1\\` и \\*звёздочки\\* и \\*\\*жирный\\*\\*\n\\- пункт один\n\\- пункт два\n\n\\> цитата\n«кавычки» и \"прямые\" и (скобка после ссылки [https://example.org/path](https://example.org/path)), конец.\nОтветь одним словом: ГОТОВ";
        assert!(same_text(ours, theirs) && same_text(theirs, ours));
        assert!(!same_text(ours, &theirs.replace("пункт два", "пункт три")));
    }

    #[test]
    fn table_texts_that_are_and_are_not_the_same() {
        for (a, b, same) in SAME_TEXT_CASES {
            assert_eq!(same_text(a, b), same, "{a:?} / {b:?}");
        }
    }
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
    /// The page named the prompt of a turn: the id it gave the message and one part of its text (`part` of `parts`, from 1).
    Prompt { chat: String, message: String, part: u64, parts: u64, text: String },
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
        "prompt" => Some(Event::Prompt {
            chat: data["conversationId"].as_str().filter(|id| valid_id(id))?.to_owned(),
            message: data["messageId"].as_str().filter(|id| !id.is_empty() && id.len() <= 128)?.to_owned(),
            part: data["part"].as_u64().unwrap_or(1),
            parts: data["parts"].as_u64().unwrap_or(1).clamp(1, 64),
            text: data["text"].as_str()?.to_owned(),
        }),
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

/// The prompts of `chat` the page named whole, oldest first: the id it gave each message and its text (parts joined). A prompt
/// of which a part is missing is not whole yet.
pub fn prompts_of(events: &[Event], chat: &str) -> Vec<(String, String)> {
    let mut order: Vec<(&str, u64)> = Vec::new();
    for event in events {
        if let Event::Prompt { chat: c, message, parts, .. } = event && c == chat && !order.iter().any(|(m, _)| m == message) {
            order.push((message, *parts));
        }
    }
    order.into_iter().filter_map(|(message, parts)| {
        let mut found: Vec<(u64, &str)> = events.iter().filter_map(|event| match event {
            Event::Prompt { chat: c, message: m, part, text, .. } if c == chat && m == message => Some((*part, text.as_str())),
            _ => None,
        }).collect();
        found.sort_by_key(|(part, _)| *part);
        found.dedup_by_key(|(part, _)| *part);
        (found.len() as u64 == parts).then(|| (message.to_owned(), found.iter().map(|(_, text)| *text).collect()))
    }).collect()
}

/// The prompt of `chat` that is ours: with one whole prompt in the chat since the click, that one, whatever the editor made of
/// the text (the text is a warning then, the second value says whether it differs); with several, the one whose text is ours.
pub fn ours_among(events: &[Event], chat: &str, text: &str) -> Option<(String, bool)> {
    let prompts = prompts_of(events, chat);
    match prompts.as_slice() {
        [] => None,
        [(message, said)] => Some((message.clone(), !same_text(said, text))),
        many => many.iter().find(|(_, said)| same_text(said, text)).map(|(message, _)| (message.clone(), false)),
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

/// Where the latest turn of `chat` stands according to the page's own stream, in event order: a
/// `conversation` event (a new request) means running again after an earlier end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// The stream named the chat and has not ended since.
    Running,
    /// The stream ended; `sure` is false when the page only stopped seeing signals (a guess).
    Ended { sure: bool },
    /// Nothing about this chat (the page has not streamed it, or the script was not there).
    Unknown,
}

impl Turn {
    /// The word the watchdog answer carries; none when the page said nothing about the chat.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Turn::Running => Some("running"),
            Turn::Ended { sure: true } => Some("ended"),
            Turn::Ended { sure: false } => Some("ended_guess"),
            Turn::Unknown => None,
        }
    }
}

/// A `turn` word received from a runner, kept only when it is one of the three it can say.
pub fn known_label(word: &str) -> Option<&'static str> {
    ["running", "ended", "ended_guess"].into_iter().find(|known| *known == word)
}

/// Pure: the turn word of a runner's answer, and the time of the event that set it (milliseconds), into an owner
/// status. `true` when there was a known word. The time lets a reader tell the end of THIS turn from an older one.
pub fn carry_turn(out: &mut Value, from: &Value) -> bool {
    let Some(label) = from["turn"].as_str().and_then(known_label) else { return false };
    out["turn"] = Value::String(label.to_owned());
    if let Some(at) = from["turn_at_ms"].as_u64() {
        out["turn_at_ms"] = Value::from(at);
    }
    true
}

/// Pure: the word and the time (milliseconds) of the last `conversation`/`done` event of the chat among raw script
/// events. A reader compares the time with the moment its prompt was sent, or with what it already read after a `done`.
pub fn turn_at(items: &[Value], chat: &str) -> Option<(&'static str, u64)> {
    let label = turn_of(&parse_all(items), chat).label()?;
    let at = items.iter().rev().find(|event| matches!(event["name"].as_str(), Some("conversation" | "done")) && event["data"]["conversationId"] == chat)?["ts"].as_u64()?;
    Some((label, at))
}

pub fn turn_of(events: &[Event], chat: &str) -> Turn {
    events.iter().fold(Turn::Unknown, |turn, event| match event {
        Event::Conversation { id, .. } if id == chat => Turn::Running,
        Event::Done { id: Some(id), uncertain, .. } if id == chat => Turn::Ended { sure: !uncertain },
        _ => turn,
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
    fn table_the_turn_of_a_chat_follows_the_event_order() {
        let done = |id: &str, uncertain| Event::Done { id: Some(id.into()), reason: "turn_complete".into(), uncertain };
        for (name, events, expected) in [
            ("nothing", vec![], Turn::Unknown),
            ("only another chat", vec![conv(B, 1), done(B, false)], Turn::Unknown),
            ("started", vec![conv(A, 1)], Turn::Running),
            ("ended", vec![conv(A, 1), done(A, false)], Turn::Ended { sure: true }),
            ("ended by a guess", vec![conv(A, 1), done(A, true)], Turn::Ended { sure: false }),
            ("a new turn after an end", vec![conv(A, 1), done(A, false), conv(A, 9)], Turn::Running),
            ("an end of another chat does not end this one", vec![conv(A, 1), done(B, false)], Turn::Running),
            ("an aborted end without a chat is not ours", vec![conv(A, 1), Event::Done { id: None, reason: "aborted".into(), uncertain: false }], Turn::Running),
            ("a failure does not change the turn", vec![conv(A, 1), Event::Failed { status: Some(429) }], Turn::Running),
        ] {
            assert_eq!(turn_of(&events, A), expected, "{name}");
        }
    }

    #[test]
    fn a_status_carries_the_turn_word_with_its_time_and_never_a_made_up_word() {
        use serde_json::json;
        let mut out = json!({"status": "unknown"});
        assert!(carry_turn(&mut out, &json!({"turn": "ended", "turn_at_ms": 1798008112940u64})));
        assert_eq!((out["turn"].as_str(), out["turn_at_ms"].as_u64()), (Some("ended"), Some(1798008112940)));
        let mut out = json!({});
        assert!(carry_turn(&mut out, &json!({"turn": "running"})));
        assert!(out.get("turn_at_ms").is_none());
        for from in [json!({"turn": "garbage", "turn_at_ms": 5}), json!({"turn_at_ms": 5}), json!({}), Value::Null] {
            let mut out = json!({});
            assert!(!carry_turn(&mut out, &from) && out.get("turn").is_none() && out.get("turn_at_ms").is_none(), "{from}");
        }
    }

    #[test]
    fn table_only_the_three_known_words_pass() {
        for (word, expected) in [("running", Some("running")), ("ended", Some("ended")), ("ended_guess", Some("ended_guess")), ("junk", None), ("", None)] {
            assert_eq!(known_label(word), expected, "{word}");
        }
    }

    #[test]
    fn table_turn_labels() {
        for (turn, label) in [
            (Turn::Running, Some("running")),
            (Turn::Ended { sure: true }, Some("ended")),
            (Turn::Ended { sure: false }, Some("ended_guess")),
            (Turn::Unknown, None),
        ] {
            assert_eq!(turn.label(), label);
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
