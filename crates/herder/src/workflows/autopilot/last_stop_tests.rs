//! Tests for `LastStop`: the stop reason kept on the chat record, and the tick that records it.
use super::roles::Reservation;
use super::tick::{self, Effect, Observation, Run};
use super::{Active, ChatRecord, LastStop, Start, last_stop_of};
use crate::adapters::chatgpt::autopilot_loop::State;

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
