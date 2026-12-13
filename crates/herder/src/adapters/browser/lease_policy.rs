use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LeaseState {
    pub generation: u64,
    pub held: bool,
    pub operations: usize,
    pub busy: bool,
    pub observer: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LeaseEvent {
    Start,
    Check,
    Tick(u64),
    AnswerReady,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LeaseAction {
    Noop,
    Claim,
    Keep,
    Renew,
    Release,
    Retire,
    Reclaim,
    Forget,
    Recheck,
    Stop,
}

pub(super) fn lease_action(state: LeaseState, event: LeaseEvent, remaining: Duration) -> LeaseAction {
    if matches!(event, LeaseEvent::Tick(generation) if generation != state.generation) {
        return LeaseAction::Noop;
    }
    if event == LeaseEvent::Stop {
        return LeaseAction::Stop;
    }
    if !state.held {
        return if event == LeaseEvent::Start { LeaseAction::Claim } else { LeaseAction::Noop };
    }
    if event == LeaseEvent::AnswerReady && state.busy {
        return LeaseAction::Recheck;
    }
    if state.operations > 0 || state.busy {
        if remaining.is_zero() { LeaseAction::Reclaim }
        else if remaining <= Duration::from_secs(60) { LeaseAction::Renew }
        else { LeaseAction::Keep }
    } else if state.observer {
        LeaseAction::Retire
    } else if remaining.is_zero() {
        LeaseAction::Forget
    } else {
        LeaseAction::Release
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_action_table() {
        let idle = LeaseState { generation: 2, held: true, operations: 0, busy: false, observer: false };
        let active = LeaseState { operations: 1, ..idle };
        let busy = LeaseState { busy: true, ..idle };
        let none = LeaseState { held: false, ..idle };
        let observer = LeaseState { observer: true, ..idle };
        let cases = [
            (none, LeaseEvent::Start, 100, LeaseAction::Claim),
            (none, LeaseEvent::Check, 0, LeaseAction::Noop),
            (active, LeaseEvent::Check, 61, LeaseAction::Keep),
            (active, LeaseEvent::Check, 60, LeaseAction::Renew),
            (busy, LeaseEvent::Check, 1, LeaseAction::Renew),
            (LeaseState { operations: 1, ..active }, LeaseEvent::Check, 61, LeaseAction::Keep),
            (idle, LeaseEvent::Check, 1, LeaseAction::Release),
            (busy, LeaseEvent::AnswerReady, 1, LeaseAction::Recheck),
            (observer, LeaseEvent::Check, 1, LeaseAction::Retire),
            (idle, LeaseEvent::Tick(1), 1, LeaseAction::Noop),
            (active, LeaseEvent::Check, 0, LeaseAction::Reclaim),
            (idle, LeaseEvent::Check, 0, LeaseAction::Forget),
            (active, LeaseEvent::Stop, 1, LeaseAction::Stop),
        ];
        for (state, event, seconds, expected) in cases {
            assert_eq!(lease_action(state, event, Duration::from_secs(seconds)), expected, "{state:?} {event:?}");
        }
    }
}
