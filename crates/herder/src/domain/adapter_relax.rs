//! How a delivery adapts to a target that is not in the state its mode needs.

use super::*;

/// Pure: when the status read could not tell the activity, a delivery that waits for the target (Start, Queue) goes through
/// the adapter's queue instead of being refused: the queue sends once the target is idle and never on top of a running turn.
/// Returns the mode and the snapshot to decide on (the activity then counts as a target the queue can prepare). Without the
/// adapter's queue nothing changes and the decision refuses as before. `Current` that names no turn asks for the soonest
/// delivery: with no turn running, or none seen, that is the queue as well.
pub fn relax_unknown(snapshot: &SessionSnapshot, mode: SendMode) -> (SendMode, SessionSnapshot) {
    let queue_ready = snapshot.capabilities.iter().any(|c| {
        c.name == SendMode::Queue.capability_name()
            && c.supported == Support::Supported
            && c.available == Availability::Available
            && c.authorized == Authorization::Authorized
    });
    match (&snapshot.activity, mode) {
        (SessionActivity::Unknown, _) if queue_ready => {
            (SendMode::Queue, SessionSnapshot { activity: SessionActivity::ColdPreparable, ..snapshot.clone() })
        }
        (SessionActivity::Idle | SessionActivity::ColdPreparable, SendMode::Current) if queue_ready => {
            (SendMode::Queue, snapshot.clone())
        }
        _ => (mode, snapshot.clone()),
    }
}

/// Pure: the check right before a send, on a status read again. The plan is fixed by then: only its state is judged, by the
/// rules of the first decision. So a queued send whose target still tells no activity goes out instead of being refused.
pub fn recheck_send(snapshot: &SessionSnapshot, planned: SendMode) -> Result<DispatchPlan, DecisionError> {
    let relaxed = (planned == SendMode::Queue).then(|| relax_unknown(snapshot, planned).1);
    decide_send(relaxed.as_ref().unwrap_or(snapshot), &SendCommand { mode: planned })
}

#[cfg(test)]
mod tests {
    use super::super::tests::snapshot;
    use super::*;

    #[test]
    fn table_an_unknown_activity_waits_in_the_queue() {
        for mode in [SendMode::Start, SendMode::Queue, SendMode::Current] {
            let (relaxed, snap) = relax_unknown(&snapshot(SessionActivity::Unknown), mode);
            assert_eq!(relaxed, SendMode::Queue, "{mode:?}");
            assert!(decide_send(&snap, &SendCommand { mode: relaxed }).is_ok(), "{mode:?}");
        }
        for activity in [SessionActivity::Idle, SessionActivity::ColdPreparable] {
            let (mode, snap) = relax_unknown(&snapshot(activity.clone()), SendMode::Start);
            assert_eq!((mode, snap.activity), (SendMode::Start, activity.clone()));
            assert_eq!(relax_unknown(&snapshot(activity), SendMode::Current).0, SendMode::Queue);
        }
        let busy = snapshot(SessionActivity::Busy { turn_id: "t".into() });
        assert_eq!(relax_unknown(&busy, SendMode::Current).0, SendMode::Current);
        let mut no_queue = snapshot(SessionActivity::Unknown);
        no_queue.capabilities.retain(|c| c.name != SendMode::Queue.capability_name());
        assert_eq!(relax_unknown(&no_queue, SendMode::Start).0, SendMode::Start, "no queue offered: refused as before");
    }

    #[test]
    fn table_the_check_before_the_send_agrees_with_the_first_decision() {
        let unknown = snapshot(SessionActivity::Unknown);
        assert_eq!(recheck_send(&unknown, SendMode::Queue).unwrap().mode, SendMode::Queue);
        for mode in [SendMode::Start, SendMode::Current] {
            assert_eq!(recheck_send(&unknown, mode), Err(DecisionError::ActivityUnknown), "{mode:?}");
        }
        let stopped = SessionSnapshot { human_stop: true, ..unknown };
        assert_eq!(recheck_send(&stopped, SendMode::Queue), Err(DecisionError::Stopped));
        let idle = snapshot(SessionActivity::Idle);
        assert_eq!(recheck_send(&idle, SendMode::Start), decide_send(&idle, &SendCommand { mode: SendMode::Start }));
    }
}
