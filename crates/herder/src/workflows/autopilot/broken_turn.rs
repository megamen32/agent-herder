//! A turn that broke off: the site gave up the answer without a final message. Live 26.12.2026 10:19: a chat wrote one
//! sentence, the page showed no stop button any more, and the run waited half an hour and stopped.
use super::{
    ChatRecord, NormalizedMessage,
    tick::{Effect, apply},
};
use crate::adapters::chatgpt::{BROKE_OFF, autopilot_loop::Event};

/// How long such a turn stays without new text before the chat is told to go on. A page loaded in the middle of a turn may
/// draw its stop button late.
const BROKEN_S: u64 = 600;

/// Pure: whether the last message is one of a turn nothing works on, unchanged for `idle_s`.
fn broken(messages: &[NormalizedMessage], idle_s: u64) -> bool {
    idle_s >= BROKEN_S && messages.last().is_some_and(|last| last.completion_status.as_deref() == Some(BROKE_OFF))
}

/// The step of a run that waits for its turn: nothing, or the word to go on when the turn broke off.
pub(super) fn go_on(chat: &mut ChatRecord, messages: &[NormalizedMessage], at: u64) -> Vec<Effect> {
    let Some(run) = chat.runtime.run.as_ref() else { return vec![] };
    let Some(input) = run.expected_user.clone().filter(|_| broken(messages, at.saturating_sub(run.state.last_progress_at))) else { return vec![] };
    apply(chat, Event::TurnBrokeOff { input, at })
}

#[test]
fn table_only_a_turn_nothing_works_on_for_ten_minutes_broke_off() {
    use crate::adapters::chatgpt::Role;
    let row = |status: Option<&str>| NormalizedMessage {
        id: "a".into(), role: Role::Assistant, text: "t".into(), attachments: vec![], create_time: None, model: None, phase: None,
        completion_status: status.map(str::to_owned), end_turn: None,
    };
    for (name, rows, idle, expected) in [
        ("ten minutes", vec![row(Some(BROKE_OFF))], BROKEN_S, true),
        ("a moment ago", vec![row(Some(BROKE_OFF))], BROKEN_S - 1, false),
        ("the page works on it", vec![row(None)], BROKEN_S, false),
        ("an older one", vec![row(Some(BROKE_OFF)), row(Some("finished_successfully"))], BROKEN_S, false),
        ("no messages", vec![], BROKEN_S, false),
    ] {
        assert_eq!(broken(&rows, idle), expected, "{name}");
    }
}
