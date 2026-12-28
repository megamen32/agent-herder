//! Deliver a recorded off only to the run that owns the chat.
use super::ChatRecord;
use crate::adapters::chatgpt::autopilot_loop::{self, Action, Event, State};

pub fn deliver_off(record: &ChatRecord, state: State) -> (State, Action) {
    if record.active.as_ref().is_some_and(|active| {
        active.off_requested && active.start.manual_key == state.run_key
    }) {
        autopilot_loop::advance(state, Event::CommandOff)
    } else {
        (state, Action::Noop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::chatgpt::autopilot_loop::Phase;
    use crate::workflows::autopilot::{Active, Start};

    #[test]
    fn autopilot_off_delivery_targets_only_the_active_run_even_when_paused() {
        let mut record = ChatRecord::new("p", "c");
        let start = Start { command_id: "a".into(), manual_key: "run-a".into(), hint: None, goal: None,
            preceding: vec![], previous_answer: None, blocked_reason: None, moves: 0 };
        record.active = Some(Active { start, off_requested: true, run_id: None });
        for (key, paused, stops) in [("run-a", false, true), ("run-a", true, true), ("run-b", true, false)] {
            let mut state = State::new(key.into(), 0);
            if paused { state.phase = Phase::Paused { reason: "waiting".into() }; }
            let (next, action) = deliver_off(&record, state);
            assert_eq!(matches!(next.phase, Phase::Stopped { .. }), stops);
            assert_eq!(matches!(action, Action::Stop { .. }), stops);
        }
    }
}
