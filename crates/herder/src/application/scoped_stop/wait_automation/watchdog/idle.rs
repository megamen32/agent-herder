pub(super) fn passive_stall(previous: &super::State, next: &super::State) -> bool {
    let mut baseline = previous.clone();
    baseline.due = next.due;
    next.pending.is_none() && baseline == *next
}

#[test]
fn stall_only_defers_a_passive_deadline() {
    let mut state = super::State::default();
    let mut next = state.clone();
    next.due = 10;
    assert!(passive_stall(&state, &next));
    next.attempts = 1;
    assert!(!passive_stall(&state, &next));
    state.pending = Some("delivery".into());
    assert!(!passive_stall(&state, &state));
}

use std::{collections::HashMap, sync::Mutex};

/// A restart may bring a passive look forward, never an action or retry.
#[derive(Default)]
pub(super) struct Schedule(Mutex<HashMap<String, u64>>);

impl Schedule {
    pub(super) fn defer(&self, session: &str, due: u64) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session.into(), due);
    }

    pub(super) fn waiting(&self, session: &str, now: u64) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .is_some_and(|due| *due > now)
    }

    pub(super) fn next(&self, after: u64) -> Option<u64> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .copied()
            .filter(|&due| due > after)
            .min()
    }

    pub(super) fn filter(&self, rows: &mut Vec<String>, now: u64) {
        let mut schedule = self.0.lock().unwrap_or_else(|e| e.into_inner());
        schedule.retain(|_, due| *due > now);
        rows.retain(|id| !schedule.contains_key(id));
    }
}

#[test]
fn idle_chats_do_not_consume_the_due_batch() {
    let schedule = Schedule::default();
    schedule.defer("quiet", 12);
    let mut rows = vec!["quiet".into(), "ready".into()];
    schedule.filter(&mut rows, 11);
    assert_eq!(rows, ["ready"]);
    assert!(!schedule.waiting("quiet", 12));
    assert_eq!(schedule.next(11), Some(12));
    assert_eq!(schedule.next(12), None);
}
