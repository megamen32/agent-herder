//! The small recovery message for a herder message that ChatGPT left unanswered.

use super::{
    ask::asked,
    output::{is_output, is_reminder},
    turn::{Author, Message},
};

pub const MESSAGE: &str = "[No answer to the message above. Go on from it.]";
/// The message stands unanswered this many first pauses (`stall`): 7 minutes at the default. A page that shows Stop is not
/// loaded again, and the site shows Stop for minutes after each load, so time is counted, not reloads.
const AFTER_STALLS: u64 = 7;
pub const MAX_IN_ROW: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision<'a> {
    None,
    Nudge { id: &'a str },
    Release,
}

pub fn is_nudge(text: &str) -> bool {
    text.trim_start().starts_with(MESSAGE)
}

fn is_herder(text: &str) -> bool {
    asked(text).is_some() || is_output(text) || is_reminder(text) || is_nudge(text)
}

/// Pure: a page loaded since the wait began (`reloads`) still shows herder's message without an answer, `waited_s` seconds
/// after the wait began. `stall_s`: the first pause before a reload.
pub fn decide<'a>(messages: &[Message<'a>], reloads: u32, waited_s: u64, stall_s: u64) -> Decision<'a> {
    if reloads == 0 || waited_s < stall_s.saturating_mul(AFTER_STALLS) {
        return Decision::None;
    }
    let Some(last) = messages
        .last()
        .filter(|m| m.author == Author::User && is_herder(m.text))
    else {
        return Decision::None;
    };
    if spent(messages) {
        Decision::Release
    } else {
        Decision::Nudge { id: last.id }
    }
}

/// Pure: the last message is herder's and all its nudges went unanswered. A read does not take such a chat up again; an
/// answer that comes after all ends this state.
pub fn spent(messages: &[Message<'_>]) -> bool {
    messages.last().is_some_and(|m| m.author == Author::User && is_herder(m.text))
        && messages
            .iter()
            .rev()
            .take_while(|m| m.author == Author::User || !m.finished)
            .filter(|m| m.author == Author::User && is_nudge(m.text))
            .count()
            >= MAX_IN_ROW
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: &'static str, text: &'static str) -> Message<'static> {
        Message {
            id,
            author: Author::User,
            text,
            finished: true,
        }
    }
    fn answer(id: &'static str, text: &'static str, finished: bool) -> Message<'static> {
        Message {
            id,
            author: Author::Assistant,
            text,
            finished,
        }
    }

    #[test]
    fn table_nudges_only_a_loaded_unanswered_herder_message_and_releases_after_two() {
        let output = "[Output of your block]\nexit 0\n";
        let nudged = vec![user("o", output), user("n1", MESSAGE), user("n2", MESSAGE)];
        for (name, rows, reloads, waited, expected) in [
            ("too soon", vec![user("o", output)], 2, 419, Decision::None),
            ("no page loaded since", vec![user("o", output)], 0, 9_000, Decision::None),
            ("owner message", vec![user("o", "hello")], 1, 420, Decision::None),
            ("assistant is writing", vec![user("o", output), answer("a", "...", false)], 1, 420, Decision::None),
            ("first", vec![user("o", output)], 1, 420, Decision::Nudge { id: "o" }),
            ("second", nudged[..2].to_vec(), 1, 420, Decision::Nudge { id: "n1" }),
            ("release", nudged, 1, 420, Decision::Release),
        ] {
            assert_eq!(decide(&rows, reloads, waited, 60), expected, "{name}");
        }
    }

    #[test]
    fn table_a_chat_is_let_go_until_an_answer_comes() {
        let output = "[Output of your block]\nexit 0\n";
        let nudged = vec![user("o", output), user("n1", MESSAGE), user("n2", MESSAGE)];
        let and = |last: Message<'static>| [nudged.clone(), vec![last]].concat();
        for (name, rows, expected) in [
            ("nothing", vec![], false),
            ("one nudge", nudged[..2].to_vec(), false),
            ("two nudges", nudged.clone(), true),
            ("an answer", and(answer("a", "DONE: x", true)), false),
            ("an answer is being written", and(answer("a", "...", false)), false),
            ("a new message of the owner", and(user("m", "hello")), false),
        ] {
            assert_eq!(spent(&rows), expected, "{name}");
        }
    }
}
