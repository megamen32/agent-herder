//! A turn that broke off: the site gave up the answer without a final message. Live 26.12.2026 10:19: a chat wrote one
//! sentence, the page showed no stop button any more, and the run waited half an hour and stopped.
use super::{
    ChatRecord, NormalizedMessage,
    tick::{Effect, apply},
};
use crate::adapters::chatgpt::{BROKE_OFF, autopilot_loop::Event};

/// How long the page stays idle before the chat is told to go on. It may look idle for a moment while it connects again.
const BROKEN_S: u64 = 300;

/// Pure: since when the turn of `messages` is without anybody who works on it, given what the last look knew.
fn idle_since(messages: &[NormalizedMessage], known: Option<u64>, at: u64) -> Option<u64> {
    let idle = messages.last().is_some_and(|last| last.completion_status.as_deref() == Some(BROKE_OFF));
    idle.then(|| known.unwrap_or(at))
}

/// The step of a run that waits for its turn, the last one of `messages`: nothing, or the word to go on when it broke off.
pub(super) fn go_on(chat: &mut ChatRecord, messages: &[NormalizedMessage], at: u64) -> Vec<Effect> {
    let Some(run) = chat.runtime.run.as_mut() else { return vec![] };
    run.state.idle_since = idle_since(messages, run.state.idle_since, at);
    let due = run.state.idle_since.is_some_and(|since| at.saturating_sub(since) >= BROKEN_S);
    let Some(input) = run.expected_user.clone().filter(|_| due) else { return vec![] };
    apply(chat, Event::TurnBrokeOff { input, at })
}

#[test]
fn table_the_wait_counts_from_the_first_idle_look_and_ends_with_the_turn() {
    use crate::adapters::chatgpt::Role;
    let row = |status: Option<&str>| NormalizedMessage { question: None,
        id: "a".into(), role: Role::Assistant, text: "t".into(), attachments: vec![], create_time: None, model: None, phase: None,
        completion_status: status.map(str::to_owned), end_turn: None, tools: None, effort: None,
    };
    for (name, rows, known, expected) in [
        ("the first idle look", vec![row(Some(BROKE_OFF))], None, Some(900)),
        ("still idle", vec![row(Some(BROKE_OFF))], Some(500), Some(500)),
        ("the page works again", vec![row(None)], Some(500), None),
        ("an older turn", vec![row(Some(BROKE_OFF)), row(Some("finished_successfully"))], Some(500), None),
        ("no messages", vec![], Some(500), None),
    ] {
        assert_eq!(idle_since(&rows, known, 900), expected, "{name}");
    }
}
