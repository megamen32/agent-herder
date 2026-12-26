//! The receipts of the sends this runner confirmed. The history of a chat may not show a prompt until its turn ends, and a
//! turn may take half an hour; the question "did this input land" is answered from here meanwhile.
use std::collections::VecDeque;

/// More sends than one profile has in flight at once; an older receipt is read from the chat itself.
const KEPT: usize = 64;

#[derive(Default)]
pub(super) struct Accepted(VecDeque<Row>);

struct Row { session: String, input: String, message: String }

impl Accepted {
    pub(super) fn keep(&mut self, session: &str, input: &str, message: &str) {
        self.0.retain(|row| row.session != session || row.input != input);
        if self.0.len() == KEPT {
            self.0.pop_front();
        }
        self.0.push_back(Row { session: session.into(), input: input.into(), message: message.into() });
    }

    pub(super) fn holds(&self, session: &str, message: &str) -> bool {
        self.0.iter().any(|row| row.session == session && row.message == message)
    }

    pub(super) fn message(&self, session: &str, input: &str) -> Option<&str> {
        self.0.iter().find(|row| row.session == session && row.input == input).map(|row| row.message.as_str())
    }
}

#[test]
fn a_receipt_is_kept_for_its_own_session_and_input_only() {
    let mut kept = Accepted::default();
    kept.keep("a", "one", "m-1");
    kept.keep("a", "two", "m-2");
    kept.keep("a", "one", "m-3");
    for (session, input, expected) in [("a", "one", Some("m-3")), ("a", "two", Some("m-2")), ("b", "one", None), ("a", "three", None)] {
        assert_eq!(kept.message(session, input), expected, "{session} {input}");
    }
    for (session, message, expected) in [("a", "m-3", true), ("a", "m-1", false), ("b", "m-3", false)] {
        assert_eq!(kept.holds(session, message), expected, "{session} {message}");
    }
}

#[test]
fn the_oldest_receipt_makes_room() {
    let mut kept = Accepted::default();
    for index in 0..=KEPT {
        kept.keep("a", &index.to_string(), "m");
    }
    assert_eq!((kept.message("a", "0"), kept.message("a", "1"), kept.0.len()), (None, Some("m"), KEPT));
}
