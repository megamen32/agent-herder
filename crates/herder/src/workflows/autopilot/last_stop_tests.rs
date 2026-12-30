//! Tests for `LastStop`: the stop reason kept on the chat record, and the tick that records it.
use super::roles::Reservation;
use super::tick::{self, Effect, Observation, Run};
use super::{Active, ChatRecord, LastStop, Start, last_stop_of};
use crate::adapters::chatgpt::{NormalizedMessage, Role, autopilot_loop::State, autopilot_turn::Status, passive::ConversationSnapshot};

fn stop(run_key: &str, reason: &str) -> Effect {
    Effect::StopRun { run_key: run_key.into(), reason: reason.into() }
}

#[test]
fn autopilot_last_stop_of_table() {
    let backoff = Effect::Backoff { until: 5 };
    let cases: Vec<(Vec<Effect>, Option<LastStop>)> = vec![
        (vec![], None),
        (vec![backoff.clone()], None),
        (vec![Effect::NotifyPaused("paused".into())], None),
        (vec![stop("k", "progress timed out")], Some(LastStop { reason: "progress timed out".into(), at: 1_800, task: None })),
        (vec![backoff, stop("k", "disabled by human")], Some(LastStop { reason: "disabled by human".into(), at: 1_800, task: None })),
    ];
    for (effects, expected) in cases {
        assert_eq!(last_stop_of(&effects, 1_800), expected, "{effects:?}");
    }
}

/// A chat whose run `run_key` is admitted and waiting for its assistant reply since second 0.
fn running(run_key: &str) -> ChatRecord {
    let reservation = Reservation { worker: "p/c".into(), summarizer: "s".into(), leader: "l".into() };
    let mut chat = ChatRecord::new("p", "c");
    chat.cursor = Some("cmd".into());
    chat.active = Some(Active {
        start: Start {
            command_id: "cmd".into(),
            manual_key: run_key.into(),
            hint: Some("three steps".into()), goal: None,
            preceding: vec![],
            previous_answer: None,
            blocked_reason: None,
            moves: 0,
        },
        off_requested: false,
        run_id: None,
    });
    chat.roles = Some(reservation.clone());
    chat.runtime.run = Some(Run {
        state: State::new(run_key.into(), 0),
        cursor: "cmd".into(),
        expected_user: None,
        human: vec![],
        goal: None,
        result: String::new(),
        callback: None,
        reservation,
        progress: None, declared: None, command_ms: None, facts: None,
    });
    chat
}

#[test]
fn autopilot_last_stop_timed_out_run_keeps_its_reason() {
    // Thirty minutes without progress: the tick stops the run with the progress timeout.
    let (chat, effects) = tick::tick(running("k"), Observation::Missing, 1_800_000);
    assert!(matches!(effects.as_slice(), [Effect::StopRun { reason, .. }] if reason == "progress timed out"));
    // The record is saved and read back before anyone asks why the run ended.
    let restored: ChatRecord = serde_json::from_slice(&serde_json::to_vec(&chat).unwrap()).unwrap();
    let task = Some("three steps".into());
    assert_eq!(restored.last_stop, Some(LastStop { reason: "progress timed out".into(), at: 1_800, task }));
    assert!(restored.runtime.run.is_none() && restored.active.is_none());
}

#[test]
fn autopilot_last_stop_run_without_a_stop_keeps_none() {
    let (chat, effects) = tick::tick(running("k"), Observation::Missing, 1_799_000);
    assert!(effects.is_empty());
    assert_eq!(chat.last_stop, None);
}

#[test]
fn autopilot_last_stop_record_without_the_field_reads_as_none() {
    // Records saved before the field existed must still load.
    let mut value = serde_json::to_value(ChatRecord::new("p", "c")).unwrap();
    value.as_object_mut().unwrap().remove("last_stop");
    let record: ChatRecord = serde_json::from_value(value).unwrap();
    assert_eq!(record.last_stop, None);
}

/// Live 24.12: the page kept an old copy of the chat, without the turn the run had stopped at, and the run was closed as
/// failed after its last step. It waits for a newer read instead, and ends by its own clock when none comes.
#[test]
fn autopilot_last_stop_an_old_copy_of_the_chat_does_not_end_the_run() {
    let message = |id: &str| {
        let answer = id.starts_with('r');
        NormalizedMessage { question: None,
            id: id.into(), text: id.into(), role: if answer { Role::Assistant } else { Role::User }, attachments: vec![],
            create_time: None, model: None, phase: None,
            completion_status: answer.then(|| "finished_successfully".into()), end_turn: answer.then_some(true), tools: None, effort: None,
        }
    };
    let read = |chat: ChatRecord, ids: &[&str], now_ms: u64| {
        let snapshot = ConversationSnapshot { messages: ids.iter().map(|id| message(id)).collect(), omitted: Some(false), contiguous_tail_start: None };
        let roles = chat.roles.clone().unwrap();
        let view = Observation::View { snapshot: &snapshot, status: Status::Ended, roles: &roles, others: &[], callback: None, receipt: None, entry_cursor: None, declared: None };
        tick::tick(chat, view, now_ms)
    };
    let mut chat = running("k");
    chat.cursor = Some("r2".into());
    let run = chat.runtime.run.as_mut().unwrap();
    (run.goal, run.expected_user, run.cursor) = (Some("three steps".into()), Some("u3".into()), "r2".into());
    chat.runtime.own_ids.insert("u3".into());
    let (chat, effects) = read(chat, &["u1", "r1", "u3", "r3"], 60_000);
    assert!(effects.is_empty() && chat.runtime.run.is_some(), "{effects:?}");
    let (_, effects) = read(chat.clone(), &["u1", "r1", "u2", "r2", "u3", "r3"], 120_000);
    assert!(matches!(effects.as_slice(), [Effect::AskLeader { result_id, .. }] if result_id == "r3"), "{effects:?}");
    let (chat, _) = read(chat, &["u1", "r1", "u3", "r3"], 1_800_000);
    assert_eq!(chat.last_stop.map(|stop| stop.reason).as_deref(), Some("progress timed out"));
}

/// Live 26.12.2026 10:19-10:49, chat 6b2f55f2: the answer to a correction broke off after one sentence, and the run waited
/// half an hour and stopped with "progress timed out". It is told to go on once the page has been idle for five minutes.
#[test]
fn a_run_whose_answer_broke_off_goes_on_instead_of_timing_out() {
    use crate::adapters::chatgpt::BROKE_OFF;
    let row = |id: &str, role: Role, status: Option<&str>| NormalizedMessage { question: None,
        id: id.into(), role, text: id.into(), attachments: vec![], create_time: None, model: None, phase: None, completion_status: status.map(str::to_owned), end_turn: None, tools: None, effort: None,
    };
    let roles = Reservation { worker: "p/c".into(), summarizer: "s".into(), leader: "l".into() };
    let see = |chat: ChatRecord, messages: Vec<NormalizedMessage>, minute: u64| {
        let snapshot = ConversationSnapshot { messages, omitted: Some(false), contiguous_tail_start: None };
        let view = Observation::View { snapshot: &snapshot, status: Status::Running, roles: &roles, others: &[], callback: None, receipt: None, entry_cursor: None, declared: None };
        tick::tick(chat, view, minute * 60_000)
    };
    let turn = |status| vec![row("cmd", Role::User, None), row("u", Role::User, None), row("a", Role::Assistant, status)];
    let look = |chat, status, minute| see(chat, turn(status), minute);
    let mut chat = running("k");
    chat.cursor = Some("u".into());
    let run = chat.runtime.run.as_mut().unwrap();
    (run.expected_user, run.cursor) = (Some("u".into()), "u".into());
    let start = look(chat, None, 1).0;

    // A long tool call without new text; the page looks idle for a moment, then works again.
    let (chat, effects) = look(start.clone(), None, 12);
    assert!(effects.is_empty(), "{effects:?}");
    let (chat, effects) = look(chat, Some(BROKE_OFF), 13);
    assert!(effects.is_empty(), "one idle look is not enough: {effects:?}");
    let chat = look(chat, None, 14).0;
    let (chat, effects) = look(chat, Some(BROKE_OFF), 18);
    assert!(effects.is_empty(), "the wait starts anew: {effects:?}");
    let (chat, effects) = look(chat, Some(BROKE_OFF), 23);
    assert!(matches!(effects.as_slice(), [Effect::SendCorrection { text, .. }] if text.contains("оборвался")), "{effects:?}");
    // The word to go on is on its way: it is not said twice, and the run lives on.
    let (chat, effects) = look(chat, Some(BROKE_OFF), 42);
    assert!(effects.is_empty() && chat.active.is_some(), "{effects:?}");

    // The broken answer belongs to the next task in the queue, not to this run.
    let command = NormalizedMessage { text: "/autopilot another".into(), ..row("next", Role::User, None) };
    let queued = || [turn(None), vec![command.clone(), row("b", Role::Assistant, Some(BROKE_OFF))]].concat();
    let mut chat = start;
    for minute in 2..=10 {
        let (after, effects) = see(chat, queued(), minute);
        assert!(!effects.iter().any(|effect| matches!(effect, Effect::SendCorrection { .. })), "minute {minute}: {effects:?}");
        chat = after;
    }
    assert_eq!(chat.queue.len(), 1, "the second task waits in the queue");
}
