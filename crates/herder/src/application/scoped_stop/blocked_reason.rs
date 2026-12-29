//! Why a delivery came back as `delivery_blocked`. The answer carries no reason to the
//! caller, so the owner's log must: a continuation that keeps failing needs a cause.
use crate::application::reconcile::DurableDispatch;

/// A short, content-free name of what the dispatch ended in. The browser diagnostic is the
/// reviewed stage and reason pair, never page text.
pub(super) fn describe(dispatch: &DurableDispatch) -> String {
    match dispatch {
        DurableDispatch::Admitted(_) => "admitted".into(),
        DurableDispatch::TurnFailed {..} => "admitted_turn_failed".into(),
        DurableDispatch::StoppedBeforeHandoff => "stopped_before_handoff".into(),
        DurableDispatch::DefinitelyNotSent(reason) => format!("not_sent {reason:?}"),
        DurableDispatch::Unknown => "outcome_unknown".into(),
        DurableDispatch::BrowserOutcomeUnknown(diagnostic) => {
            format!("browser_outcome_unknown {}", serde_json::to_string(diagnostic).unwrap_or_default())
        }
        DurableDispatch::NotClaimed => "not_claimed".into(),
    }
}

/// Logs the cause and gives the status the caller sees.
pub(super) fn log_blocked(session: &str, dispatch: &DurableDispatch) -> &'static str {
    crate::application::log_queue::line(format!("[deliver {session}] blocked: {}", describe(dispatch)));
    "blocked"
}

/// A dispatch that never entered the native handoff is safe to repeat.
pub(super) fn refusal(dispatch: &DurableDispatch) -> Option<&'static str> {
    match dispatch {
        DurableDispatch::NotClaimed => Some("refused:not_claimed"),
        _ => None,
    }
}

#[test]
fn every_dispatch_that_blocks_a_delivery_has_a_name() {
    for (dispatch, expected) in [
        (DurableDispatch::StoppedBeforeHandoff, "stopped_before_handoff"),
        (DurableDispatch::Unknown, "outcome_unknown"),
        (DurableDispatch::NotClaimed, "not_claimed"),
        (DurableDispatch::DefinitelyNotSent(None), "not_sent None"),
        (DurableDispatch::DefinitelyNotSent(Some("busy".into())), "not_sent Some(\"busy\")"),
    ] {
        assert_eq!(describe(&dispatch), expected);
    }
}

#[test]
fn not_claimed_is_a_repeatable_refusal_not_an_unknown_delivery() {
    assert_eq!(
        refusal(&DurableDispatch::NotClaimed),
        Some("refused:not_claimed")
    );
    assert_eq!(refusal(&DurableDispatch::Unknown), None);
}
