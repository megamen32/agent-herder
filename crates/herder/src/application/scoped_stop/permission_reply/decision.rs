use serde_json::Value;

/// Decide from the retained journal only. This must precede pending native
/// observation, including a hold or changed order after an earlier dispatch.
#[derive(Debug, PartialEq)]
pub(super) enum RetainedDecision {
    Fresh,
    Replay(Value),
    Refuse(&'static str),
}

pub(super) fn decide_retained(
    previous: Option<(&str, Option<&str>)>,
    payload: Option<&str>,
) -> RetainedDecision {
    let Some((hash, result)) = previous else {
        return RetainedDecision::Fresh;
    };
    if payload.is_some_and(|p| p != hash) {
        return RetainedDecision::Refuse("not_attempted");
    }
    if payload.is_none() {
        return RetainedDecision::Refuse("unknown");
    }
    // An absent or malformed retained result remains a one-shot fence.
    result
        .and_then(|r| serde_json::from_str(r).ok())
        .map(RetainedDecision::Replay)
        .unwrap_or(RetainedDecision::Refuse("unknown"))
}

/// Decide only from observations made before a durable claim. UNKNOWN after
/// any native dispatch remains a journal receipt, not a new pending decision.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PendingDecision {
    Refuse(&'static str),
    Show,
    Changed,
    Send,
}

pub(super) fn decide_pending(
    held: bool,
    has_payload: bool,
    expected_hash: Option<&str>,
    observed_hash: Option<&str>,
) -> PendingDecision {
    if held {
        return PendingDecision::Refuse("unsupported");
    }
    let Some(observed) = observed_hash else {
        return PendingDecision::Refuse("not_attempted");
    };
    if !has_payload {
        return PendingDecision::Show;
    }
    if expected_hash != Some(observed) {
        return PendingDecision::Changed;
    }
    PendingDecision::Send
}
