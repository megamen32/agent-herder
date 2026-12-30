//! The small recovery message for a herder message that ChatGPT left unanswered.

use super::{
    ask::asked,
    output::{is_output, is_reminder},
    turn::{Author, Message},
};

pub const MESSAGE: &str = "[No answer to the message above. Go on from it.]";
pub const AFTER_RELOADS: u32 = 3;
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

/// Pure: decide only after loaded pages repeatedly showed the same herder message without an answer.
pub fn decide<'a>(messages: &[Message<'a>], reloads: u32) -> Decision<'a> {
    if reloads < AFTER_RELOADS {
        return Decision::None;
    }
    let Some(last) = messages
        .last()
        .filter(|m| m.author == Author::User && is_herder(m.text))
    else {
        return Decision::None;
    };
    let nudges = messages
        .iter()
        .rev()
        .take_while(|m| m.author == Author::User || !m.finished)
        .filter(|m| m.author == Author::User && is_nudge(m.text))
        .count();
    if nudges >= MAX_IN_ROW {
        Decision::Release
    } else {
        Decision::Nudge { id: last.id }
    }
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
        for (name, rows, reloads, expected) in [
            ("too soon", vec![user("o", output)], 2, Decision::None),
            ("owner message", vec![user("o", "hello")], 3, Decision::None),
            (
                "assistant is writing",
                vec![user("o", output), answer("a", "...", false)],
                3,
                Decision::None,
            ),
            (
                "first",
                vec![user("o", output)],
                3,
                Decision::Nudge { id: "o" },
            ),
            (
                "second",
                vec![user("o", output), user("n1", MESSAGE)],
                3,
                Decision::Nudge { id: "n1" },
            ),
            (
                "release",
                vec![user("o", output), user("n1", MESSAGE), user("n2", MESSAGE)],
                3,
                Decision::Release,
            ),
        ] {
            assert_eq!(decide(&rows, reloads), expected, "{name}");
        }
    }
}
