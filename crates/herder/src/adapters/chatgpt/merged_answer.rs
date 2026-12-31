//! ChatGPT joins the final messages of a finished turn into one: a new id, the texts one after another, and the ids of the
//! parts beside it (`source_message_ids`). The stream named the last part, and herder already told others about the turn
//! under that id. Live 24.12: the part was laid over the page's rows as a second answer, after the newer turn, and the
//! autopilot waited half an hour for the end of a turn that had ended. Pure.
use super::{NormalizedMessage, answer_events::Confirmed};
use serde_json::Value;

/// A joined answer of the page and the messages it was made of (`merged` of `read.js`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
struct Merged {
    id: String,
    sources: Vec<String>,
}

/// Pure: a joined answer keeps the id its stream gave the turn, with the whole text of the page: one row, one id for good.
/// `tail` is the id the page's reading starts its unbroken part with; it follows the row it names.
pub(super) fn keep_stream_ids(rows: &mut [NormalizedMessage], turns: &mut [Confirmed], merged: &Value, tail: &mut Option<String>) {
    let merged: Vec<Merged> = serde_json::from_value(merged.clone()).unwrap_or_default();
    for turn in turns {
        let id = &turn.answer.message_id;
        if rows.iter().any(|row| row.id == *id) {
            continue;
        }
        let joined = merged.iter().find(|joined| joined.sources.contains(id));
        let Some(row) = joined.and_then(|joined| rows.iter_mut().find(|row| row.id == joined.id)) else { continue };
        if tail.as_ref() == Some(&row.id) {
            *tail = Some(id.clone());
        }
        row.id = id.clone();
        turn.answer.text = row.text.clone();
    }
}

/// Pure: while the page shows its Stop button, the last answer has not ended, whatever its row says. One turn may hold
/// several final messages, each with an end of its own (live 26.12: the autopilot took the first of them for the result
/// and wrote into a chat that worked on for half an hour). No button proves nothing: a hidden tab does not draw it.
pub(super) fn still_writing(rows: &mut [NormalizedMessage], page_busy: bool) {
    if let Some(last) = rows.last_mut().filter(|last| page_busy && last.role == super::Role::Assistant) {
        last.end_turn = None;
        last.completion_status = Some("in_progress".into());
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Role, answer_events::{Answer, overlay_turns}, autopilot_turn::{Status, Turn, classify_turn}};
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn row(id: &str, role: Role, ended: bool) -> NormalizedMessage {
        NormalizedMessage { question: None, id: id.into(), role, text: format!("whole {id}"), attachments: vec![], create_time: Some(1.0), model: None, phase: None,
            completion_status: Some("finished_successfully".into()), end_turn: ended.then_some(true), tools: None, effort: None }
    }
    fn turn(prompt: &str, answer: &str) -> Confirmed {
        let part = |id: &str| Answer { message_id: id.into(), text: format!("part {id}") };
        Confirmed { prompt: Some(part(prompt)), answer: part(answer), tools: None, at_ms: Some(2_000) }
    }

    #[test]
    fn table_a_joined_answer_is_one_row_under_the_id_that_was_already_reported() {
        let user = |id: &str| row(id, Role::User, false);
        let done = |id: &str| row(id, Role::Assistant, true);
        let step = |id: &str| row(id, Role::Assistant, false);
        let joined = json!([{"id": "joined", "sources": ["part", "a1"]}]);
        for (name, mut rows, mut turns, merged, expected) in [
            ("the turn before the last", vec![user("u1"), done("joined"), user("u2"), done("a2")], vec![turn("u1", "a1")], joined.clone(), "u1 a1 u2 a2"),
            ("renamed after it was reported: the same id, no second answer", vec![user("u1"), done("joined")], vec![turn("u1", "a1")], joined.clone(), "u1 a1"),
            ("the page does not say what it joined", vec![user("u1"), done("joined"), user("u2"), done("a2")], vec![turn("u1", "a1")], Value::Null, "u1 joined a1 u2 a2"),
            ("the page has neither the prompt nor the answer", vec![user("u1"), done("joined")], vec![turn("u1", "a1"), turn("u2", "a2")], joined.clone(), "u1 a1 u2 a2"),
            ("the page has the prompt only", vec![user("u1"), done("joined"), user("u2")], vec![turn("u1", "a1"), turn("u2", "a2")], joined.clone(), "u1 a1 u2 a2"),
            ("a step before a tool call is no end", vec![user("u1"), step("joined"), step("s2")], vec![], joined.clone(), "u1 joined s2"),
        ] {
            keep_stream_ids(&mut rows, &mut turns, &merged, &mut None);
            overlay_turns(&mut rows, &turns);
            assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>().join(" "), expected, "{name}");
            assert!(rows.iter().filter(|row| row.id == "a1" && merged != Value::Null).all(|row| row.text == "whole joined"), "{name}: the page has the whole text");
        }
    }

    #[test]
    fn the_unbroken_part_of_a_reading_keeps_its_start() {
        let mut tail = Some("joined".to_owned());
        let mut rows = vec![row("joined", Role::Assistant, true), row("u2", Role::User, false)];
        keep_stream_ids(&mut rows, &mut [turn("u1", "a1")], &json!([{"id": "joined", "sources": ["a1"]}]), &mut tail);
        assert_eq!((tail.as_deref(), rows[0].id.as_str()), (Some("a1"), "a1"));
    }

    /// Without the page's word about the parts the stream's row still stays in its own turn.
    #[test]
    fn the_next_answer_ends_the_chat_whatever_the_site_did_to_the_one_before() {
        for merged in [Value::Null, json!([{"id": "joined", "sources": ["part", "a1"]}])] {
            let mut rows = vec![row("u1", Role::User, false), row("joined", Role::Assistant, true), row("u2", Role::User, false), row("a2", Role::Assistant, true)];
            let mut turns = vec![turn("u1", "a1")];
            keep_stream_ids(&mut rows, &mut turns, &merged, &mut None);
            overlay_turns(&mut rows, &turns);
            let (now, limit) = (Duration::from_secs(1), Duration::from_secs(1800));
            assert!(matches!(classify_turn(&rows, Status::Ended, Some("u2"), now, now, limit), Turn::Completed { assistant_id, .. } if assistant_id == "a2"), "{merged}");
        }
    }

    /// Live 26.12, chat 6b2f052c: the first of several final messages of one turn, read while the page still showed Stop.
    #[test]
    fn table_an_answer_has_not_ended_while_the_page_shows_stop() {
        let (user, final_part) = (row("u1", Role::User, false), row("a1", Role::Assistant, true));
        for (name, rows, busy, ended) in [
            ("the page works on", vec![user.clone(), final_part.clone()], true, false),
            ("no button: the row stands", vec![user.clone(), final_part.clone()], false, true),
            ("the prompt of a new turn is left alone", vec![final_part, user], true, false),
        ] {
            let mut read = rows.clone();
            still_writing(&mut read, busy);
            let last = read.last().unwrap();
            assert_eq!(last.end_turn == Some(true) && last.completion_status.as_deref() == Some("finished_successfully"), ended, "{name}");
            if rows.last().is_some_and(|last| last.role == Role::User) { assert_eq!(read, rows, "{name}"); }
        }
    }
}
