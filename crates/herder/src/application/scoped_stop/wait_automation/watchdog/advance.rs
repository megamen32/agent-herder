//! Pure stall decision over two observed samples.
use super::*;

pub(super) fn runtime(action: Action) -> Action {
    match action {
        Action::StartFreshChat => Action::Escalate,
        other => other,
    }
}
pub(super) fn advance(
    mut s: State,
    now: u64,
    text: Option<&str>,
    interval: u64,
    cooldown: u64,
) -> (State, Action) {
    let hash = text.map(|t| hex(&Sha256::digest(t.as_bytes())));
    let snapshot = |message, at| Snapshot {
        message,
        at,
        status: Status::Working,
        human_question: false,
        human_stop: false,
    };
    let action = runtime(decide(
        s.hash
            .as_deref()
            .filter(|_| !s.interrupted_sample)
            .map(|h| snapshot(Some(h), s.at)),
        snapshot(hash.as_deref(), now),
        now,
        Config {
            interval,
            cooldown,
            max_attempts: 3,
            strategy: Strategy::Continue,
        },
        History {
            attempts: s.attempts,
            last_restart: s.last_restart,
            escalated: s.escalated,
        },
    ));
    s.interrupted_sample = false;
    if s.hash != hash && hash.is_some() {
        s.attempts = 0;
        s.escalated = false;
    }
    if action == Action::StopAndContinue {
        s.last_restart = Some(now);
    }
    if action == Action::Escalate {
        s.escalated = true;
    }
    if hash.is_none() {
        s.interrupted_sample = true;
    }
    if action != Action::Noop {
        s.at = now;
        s.hash = hash;
    }
    s.failures = 0;
    s.due = now.saturating_add(interval);
    (s, action)
}

#[test]
fn watchdog_debounces_escalates_once_and_resets_on_progress() {
    let mut state = State::default();
    for (now, text, action) in [
        (1, "a", Action::TakeSnapshot),
        (5, "a", Action::Noop),
        (11, "a", Action::StopAndContinue),
        (21, "a", Action::Noop),
        (31, "a", Action::StopAndContinue),
        (51, "a", Action::StopAndContinue),
        (71, "a", Action::Escalate),
        (91, "a", Action::Noop),
        (111, "b", Action::TakeSnapshot),
        (131, "b", Action::StopAndContinue),
    ] {
        let (next, actual) = advance(state, now, Some(text), 10, 20);
        assert_eq!(actual, action, "at {now}");
        state = next;
        if actual == Action::StopAndContinue {
            state.attempts += 1;
        }
    }
    assert_eq!(state.attempts, 1);
    assert_eq!(runtime(Action::StartFreshChat), Action::Escalate);
}

#[test]
fn watchdog_missing_sample_requires_new_baseline_without_resetting_attempts() {
    let (mut state, _) = advance(State::default(), 1, Some(""), 10, 10);
    state.attempts = 3;
    state.interrupted_sample = true;
    let (state, action) = advance(state, 11, Some(""), 10, 10);
    assert_eq!(action, Action::TakeSnapshot);
    assert_eq!(advance(state, 21, Some(""), 10, 10).1, Action::Escalate);
}
