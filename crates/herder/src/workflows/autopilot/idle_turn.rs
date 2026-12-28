//! A turn that ended without a single tool call, in an account whose executor works through an app. ChatGPT may see the app
//! and still call nothing: it answers at once instead of thinking first (live since 26.12.2026). Whether it does is chance in
//! a new chat (28.12.2026: 9 of 13 called), but a chat that has once answered so goes on answering so (0 of 6 called, asked
//! again or told to call). So a chat that called nothing in its first turn is given up, and its task starts anew in a
//! new one. A chat that has done work before is told once to call; then the leader decides.
use super::{Start, declared::claims_end, new_chat, tick::Run};
pub use crate::adapters::chatgpt::autopilot_loop::{CALL_NOW, MAX_IDLE_TURNS};
use crate::adapters::chatgpt::NormalizedMessage;

/// Minutes between the answer without a call and the next new chat, chat after chat. The share of chats that call changes
/// through the day, so the later ones wait. Each wait is shorter than the time a run may stand still.
const RESTART_WAITS_MIN: [u64; 6] = [0, 0, 0, 0, 10, 20];

/// What follows a finished turn.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Next {
    /// The turn is reviewed like any other.
    Review,
    /// The executor is told to call its tool, in the same chat.
    CallNow,
    /// The task starts anew in a new chat.
    Restart,
    /// The same, once some minutes have passed.
    Later,
}

/// Pure: whether the turn is known to have called nothing although the work goes on. `app`: the settings name the app the
/// executor works through. `tools`: whether the turn called anything, when the read knows. `claimed`: the executor called
/// its goal done or blocked.
fn is_idle(app: bool, tools: Option<bool>, claimed: bool) -> bool {
    app && tools == Some(false) && !claimed
}

/// Pure: what follows a turn without a call. `restarts`: how often the task has started anew before this chat; None when the
/// chat holds more than the task and one answer. `minutes`: how long ago the turn ended.
fn after(idle_turns: usize, restarts: Option<u32>, minutes: u64) -> Next {
    let wait = restarts.and_then(|count| RESTART_WAITS_MIN.get(count as usize));
    match wait {
        Some(wait) if minutes >= *wait => Next::Restart,
        Some(_) => Next::Later,
        None if idle_turns < MAX_IDLE_TURNS => Next::CallNow,
        None => Next::Review,
    }
}

/// Pure: what follows the finished turn `answer` of `run`.
pub(super) fn next(run: &Run, start: &Start, app: bool, answer: &NormalizedMessage, at: u64) -> Next {
    if !is_idle(app, answer.tools, claims_end(run)) {
        return Next::Review;
    }
    let first = run.expected_user.is_none() && run.state.results.is_empty() && run.human.is_empty();
    let restarts = opening(start).filter(|_| first).map(new_chat::restarts);
    after(run.state.idle_turns, restarts, minutes_since(answer, at))
}

/// Pure: the text the chat was opened with, when the command opened it. A command written into a chat with a history
/// stands on that history, and a new chat would not have it.
pub(super) fn opening(start: &Start) -> Option<&str> {
    let [task] = start.preceding.as_slice() else { return None };
    (task.id == start.command_id).then_some(task.text.as_str())
}

/// Pure: whole minutes since the answer was written; an answer without a time counts as an old one.
fn minutes_since(answer: &NormalizedMessage, at: u64) -> u64 {
    answer.create_time.map_or(u64::MAX, |written| at.saturating_sub(written as u64) / 60)
}

#[test]
fn table_only_a_turn_known_to_have_called_nothing_is_idle() {
    for (name, app, tools, claimed, expected) in [
        ("nothing called", true, Some(false), false, true),
        ("a tool was called", true, Some(true), false, false),
        ("unknown", true, None, false, false),
        ("no app in the settings", false, Some(false), false, false),
        ("the end of the work needs no call", true, Some(false), true, false),
    ] {
        assert_eq!(is_idle(app, tools, claimed), expected, "{name}");
    }
}

#[test]
fn table_what_follows_a_turn_without_a_call() {
    let last = RESTART_WAITS_MIN.len() as u32;
    for (name, idle_turns, restarts, minutes, expected) in [
        ("the first turn of a task", 0, Some(0), 0, Next::Restart),
        ("too many in a row: a wait", 0, Some(4), 9, Next::Later),
        ("the wait is over", 0, Some(4), 10, Next::Restart),
        ("the last new chat", 0, Some(last - 1), 20, Next::Restart),
        ("new chats are spent", 0, Some(last), 500, Next::CallNow),
        ("spent, and the word did not help", MAX_IDLE_TURNS, Some(last), 500, Next::Review),
        ("a chat that has done work", 0, None, 0, Next::CallNow),
        ("the word did not help there", MAX_IDLE_TURNS, None, 0, Next::Review),
    ] {
        assert_eq!(after(idle_turns, restarts, minutes), expected, "{name}");
    }
}

#[test]
fn a_wait_for_a_new_chat_never_outlasts_a_run_without_progress() {
    assert!(RESTART_WAITS_MIN.iter().all(|wait| *wait < 30));
}

#[test]
fn an_answer_without_a_time_is_an_old_one() {
    let answer = |create_time| NormalizedMessage {
        id: "a".into(), role: crate::adapters::chatgpt::Role::Assistant, text: String::new(), attachments: vec![], create_time,
        model: None, phase: None, completion_status: None, end_turn: None, tools: None, effort: None,
    };
    for (created, at, expected) in [(Some(100.9), 219, 1), (Some(100.0), 90, 0), (None, 90, u64::MAX)] {
        assert_eq!(minutes_since(&answer(created), at), expected, "{created:?}");
    }
}
