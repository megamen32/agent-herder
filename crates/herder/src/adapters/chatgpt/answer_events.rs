//! The text of an answer as the page's own stream carried it (`answer` events of `assets/chatgpt-network.js`, built from
//! the stream's delta patches), laid over the rows of a read. A tab that streamed the turn keeps a cache without the end
//! of the answer (`end_turn`, `finished_successfully`); the stream has it. Pure: events in, answers out; no request.
use super::{NormalizedMessage, Role};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub message_id: String,
    pub text: String,
}

fn chat_of(event: &Value) -> Option<&str> {
    event["data"]["conversationId"].as_str()
}

/// Pure: the answers of the latest turn of `chat` whose chunks all arrived and whose message says it ended, in order of
/// arrival. A chunk numbered 1 starts its message anew (a resumed stream sends the text again).
fn assembled(events: &[&Value]) -> Vec<(String, Answer)> {
    struct Group {
        parts: usize,
        chunks: BTreeMap<usize, String>,
        complete: bool,
    }
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for event in events.iter().filter(|event| event["name"] == "answer") {
        let data = &event["data"];
        let (Some(id), Some(part), Some(parts), Some(text)) =
            (data["messageId"].as_str(), data["part"].as_u64(), data["parts"].as_u64(), data["text"].as_str())
        else {
            continue;
        };
        if part == 0 || parts == 0 || part > parts {
            continue;
        }
        let group = groups.entry(id.to_owned()).or_insert_with(|| Group { parts: 0, chunks: BTreeMap::new(), complete: false });
        if part == 1 {
            *group = Group { parts: parts as usize, chunks: BTreeMap::new(), complete: false };
        }
        group.chunks.insert(part as usize, text.to_owned());
        group.complete = data["complete"] == true;
        order.retain(|known| known != id);
        order.push(id.to_owned());
    }
    order
        .into_iter()
        .filter_map(|id| {
            let group = groups.remove(&id)?;
            let whole = group.parts > 0 && (1..=group.parts).all(|part| group.chunks.contains_key(&part));
            (whole && group.complete).then(|| {
                let text = (1..=group.parts).filter_map(|part| group.chunks.get(&part)).cloned().collect::<String>();
                (id.clone(), Answer { message_id: id, text })
            })
        })
        .collect()
}

/// Pure: the answer that ended the latest turn of `chat`, from the events of the browser's ring.
/// - The turn is the one after the chat's latest `conversation` event.
/// - It must have ended: a `done` after it, not uncertain.
/// - A `done` that names the message (`currentMessageId`, the page's `conversation-turn-complete`) must name the answer
///   that was assembled; a `done` without a name (the stream's own end) takes the last whole answer.
pub fn confirmed(items: &[Value], chat: &str) -> Option<Answer> {
    let mine: Vec<&Value> = items.iter().filter(|event| chat_of(event) == Some(chat)).collect();
    let start = mine.iter().rposition(|event| event["name"] == "conversation")?;
    let turn = &mine[start + 1..];
    let done = turn.iter().rev().find(|event| event["name"] == "done" && event["data"]["uncertain"] != true)?;
    let answers = assembled(turn);
    match done["data"]["currentMessageId"].as_str() {
        Some(id) => answers.into_iter().find(|(known, _)| known == id).map(|(_, answer)| answer),
        None => answers.into_iter().last().map(|(_, answer)| answer),
    }
}

/// Pure: lay the answer over the rows: the row of that message gets the whole text and the end of the turn; a cache that
/// does not have the message yet gets a row for it.
pub fn overlay(rows: &mut Vec<NormalizedMessage>, answer: &Answer) {
    match rows.iter_mut().find(|row| row.id == answer.message_id && row.role == Role::Assistant) {
        Some(row) => {
            row.text = answer.text.clone();
            row.end_turn = Some(true);
            row.completion_status = Some("finished_successfully".into());
            row.phase.get_or_insert_with(|| "final".into());
        }
        None => rows.push(NormalizedMessage {
            id: answer.message_id.clone(),
            role: Role::Assistant,
            text: answer.text.clone(),
            attachments: Vec::new(),
            create_time: None,
            model: None,
            phase: Some("final".into()),
            completion_status: Some("finished_successfully".into()),
            end_turn: Some(true),
        }),
    }
}

impl super::ChatGptReader {
    /// The answer that ended the latest turn of the chat, from the stream of the page's own script; `None` when the
    /// stream said nothing whole about it (no script, an aborted stream, a turn with no named end).
    pub(crate) async fn confirmed_answer(&mut self, chat: &str) -> Option<Answer> {
        let items = self.cdp.ring_events(chat).await?;
        confirmed(&items, chat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CHAT: &str = "6b2b8c27-fab0-83e8-84e9-782dd4d8bd0c";
    const OTHER: &str = "6b2b8c27-fab0-83e8-84e9-782dd4d8bd0d";

    fn conversation(chat: &str) -> Value {
        json!({"name": "conversation", "data": {"conversationId": chat, "startedAt": 1}})
    }
    fn answer(chat: &str, id: &str, part: u64, parts: u64, text: &str, complete: bool) -> Value {
        json!({"name": "answer", "data": {"conversationId": chat, "messageId": id, "part": part, "parts": parts, "text": text, "complete": complete}})
    }
    fn done(chat: &str, reason: &str, current: Option<&str>, uncertain: bool) -> Value {
        let mut data = json!({"conversationId": chat, "reason": reason});
        if let Some(id) = current {
            data["currentMessageId"] = json!(id);
        }
        if uncertain {
            data["uncertain"] = json!(true);
        }
        json!({"name": "done", "data": data})
    }
    fn text_of(found: Option<Answer>) -> Option<(String, String)> {
        found.map(|answer| (answer.message_id, answer.text))
    }

    #[test]
    fn the_whole_answer_of_a_turn_is_confirmed_by_the_message_the_page_names() {
        let items = [conversation(CHAT), answer(CHAT, "a1", 1, 2, "whole ", true), answer(CHAT, "a1", 2, 2, "answer", true), done(CHAT, "turn_complete", Some("a1"), false)];
        assert_eq!(text_of(confirmed(&items, CHAT)), Some(("a1".into(), "whole answer".into())));
        // The stream's own end names nothing: the last whole answer is the answer.
        let items = [conversation(CHAT), answer(CHAT, "a1", 1, 1, "text", true), done(CHAT, "done", None, false)];
        assert_eq!(text_of(confirmed(&items, CHAT)), Some(("a1".into(), "text".into())));
    }

    #[test]
    fn nothing_is_confirmed_unless_the_turn_ended_the_answer_is_whole_and_it_is_the_one_named() {
        let named = |id: &str| done(CHAT, "turn_complete", Some(id), false);
        for (name, items) in [
            ("no done yet", vec![conversation(CHAT), answer(CHAT, "a1", 1, 1, "t", true)]),
            ("an uncertain done", vec![conversation(CHAT), answer(CHAT, "a1", 1, 1, "t", true), done(CHAT, "aborted", None, true)]),
            ("the message is not complete", vec![conversation(CHAT), answer(CHAT, "a1", 1, 1, "t", false), named("a1")]),
            ("a chunk is missing", vec![conversation(CHAT), answer(CHAT, "a1", 1, 3, "a", true), answer(CHAT, "a1", 3, 3, "c", true), named("a1")]),
            ("the page names another message", vec![conversation(CHAT), answer(CHAT, "a1", 1, 1, "t", true), named("a2")]),
            ("no conversation event", vec![answer(CHAT, "a1", 1, 1, "t", true), named("a1")]),
            ("another chat", vec![conversation(OTHER), answer(OTHER, "a1", 1, 1, "t", true), done(OTHER, "done", None, false)]),
        ] {
            assert_eq!(confirmed(&items, CHAT), None, "{name}");
        }
    }

    #[test]
    fn an_older_turn_never_answers_for_the_new_one() {
        let items = [
            conversation(CHAT), answer(CHAT, "old", 1, 1, "old answer", true), done(CHAT, "done", None, false),
            conversation(CHAT),
        ];
        assert_eq!(confirmed(&items, CHAT), None, "the new turn runs");
        let items = [
            conversation(CHAT), answer(CHAT, "old", 1, 1, "old answer", true), done(CHAT, "done", None, false),
            conversation(CHAT), answer(CHAT, "new", 1, 1, "new answer", true), done(CHAT, "turn_complete", Some("new"), false),
        ];
        assert_eq!(text_of(confirmed(&items, CHAT)), Some(("new".into(), "new answer".into())));
    }

    #[test]
    fn a_resumed_stream_replaces_the_text_and_a_turn_with_tools_keeps_each_message() {
        let items = [
            conversation(CHAT),
            answer(CHAT, "a1", 1, 1, "cut", false), answer(CHAT, "a1", 1, 1, "cut and the rest", true),
            answer(CHAT, "a2", 1, 1, "second", true),
            done(CHAT, "turn_complete", Some("a1"), false),
        ];
        assert_eq!(text_of(confirmed(&items, CHAT)), Some(("a1".into(), "cut and the rest".into())));
        let named_second = [items[0].clone(), items[1].clone(), items[2].clone(), items[3].clone(), done(CHAT, "turn_complete", Some("a2"), false)];
        assert_eq!(text_of(confirmed(&named_second, CHAT)), Some(("a2".into(), "second".into())));
    }

    fn row(id: &str, text: &str) -> NormalizedMessage {
        NormalizedMessage { id: id.into(), role: Role::Assistant, text: text.into(), attachments: vec![], create_time: Some(1.0), model: None, phase: None, completion_status: None, end_turn: None }
    }

    /// Live 23.12: the hidden tab showed 84 characters of an answer of 2573, with no end of the turn.
    #[test]
    fn the_stream_text_replaces_the_part_a_lagging_cache_shows_and_adds_the_end() {
        let (partial, whole) = ("a".repeat(84), "b".repeat(2573));
        let mut rows = vec![row("u1", "prompt"), row("a1", &partial)];
        overlay(&mut rows, &Answer { message_id: "a1".into(), text: whole.clone() });
        assert_eq!((rows[1].text.len(), rows[1].end_turn, rows[1].completion_status.as_deref(), rows[1].phase.as_deref()), (2573, Some(true), Some("finished_successfully"), Some("final")));
        assert_eq!(rows[0].text, "prompt");
        // A cache that does not have the message at all gets a row for it.
        let mut rows = vec![row("u1", "prompt")];
        overlay(&mut rows, &Answer { message_id: "a1".into(), text: whole });
        assert_eq!((rows.len(), rows[1].id.as_str(), rows[1].end_turn), (2, "a1", Some(true)));
    }
}
