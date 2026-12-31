//! Pure decisions used by `check_stall`.
//!
//! Keep the watchdog's compatibility edges explicit here: due gating, identity
//! resets, history fallback, retry/admission and post-action scheduling.
use super::*;

pub(super) fn before_due(now: u64, due: u64) -> bool {
    now < due
}

pub(super) fn idle_wait_blocks(has_pending: bool, idle_waiting: bool) -> bool {
    !has_pending && idle_waiting
}

pub(super) fn reset_identity(
    generation_changed: bool,
    input_changed: bool,
    pending_matches: bool,
) -> bool {
    generation_changed || (input_changed && !pending_matches)
}

/// Reset per-input state while preserving only the cross-generation spacing
/// guard. A same-generation input change intentionally preserves nothing.
pub(super) fn reset_state(previous: &State, generation_changed: bool) -> State {
    let mut next = State::default();
    if generation_changed {
        next.auto.sent_at = previous.auto.sent_at;
        next.sent_for = previous.sent_for.clone();
    }
    next
}

pub(super) enum SampleChoice {
    Use(Value),
    NeedHistory(String),
    Unavailable,
}

pub(super) struct SampleFallback {
    pub failures: u32,
    pub choice: SampleChoice,
}

/// Resolve a snapshot or the existing native-history fallback. An unbound
/// observation increments failures up to ten; history is requested from the
/// third failure only when an expected receipt exists. `Some(None)` means
/// history was already read and contained no settled answer.
pub(super) fn sample_value(
    observation: Option<Value>,
    bound: bool,
    failures: u32,
    expected: Option<&str>,
    history: Option<&Option<Value>>,
) -> SampleFallback {
    if bound {
        return SampleFallback {
            failures,
            choice: observation.map_or(SampleChoice::Unavailable, SampleChoice::Use),
        };
    }

    let failures = (failures + 1).min(10);
    if failures < 3 {
        return SampleFallback {
            failures,
            choice: SampleChoice::Unavailable,
        };
    }

    match (expected, history) {
        (Some(_), Some(Some(value))) => SampleFallback {
            failures,
            choice: SampleChoice::Use(value.clone()),
        },
        (Some(expected), None) => SampleFallback {
            failures,
            choice: SampleChoice::NeedHistory(expected.to_owned()),
        },
        _ => SampleFallback {
            failures,
            choice: SampleChoice::Unavailable,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RetryDecision {
    None,
    WaitForIdle,
    RetryNow,
}

pub(super) fn retry_pending(has_retry: bool, idle: bool) -> RetryDecision {
    match (has_retry, idle) {
        (false, _) => RetryDecision::None,
        (true, false) => RetryDecision::WaitForIdle,
        (true, true) => RetryDecision::RetryNow,
    }
}

pub(super) fn admit_continuation(
    has_retry: bool,
    idle: bool,
    enabled: bool,
    has_pending: bool,
) -> bool {
    !has_retry && idle && enabled && !has_pending
}

pub(super) fn resume_only(idle_only: bool) -> bool {
    idle_only
}

pub(super) fn watch_closely(running: bool, action: &Action) -> bool {
    running || *action == Action::StopAndContinue
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ActionDisposition {
    Escalate,
    Deliver,
    Save,
}

pub(super) fn action_disposition(action: Action) -> ActionDisposition {
    match action {
        Action::Escalate => ActionDisposition::Escalate,
        Action::StopAndContinue => ActionDisposition::Deliver,
        Action::Noop | Action::TakeSnapshot | Action::StartFreshChat => ActionDisposition::Save,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_gate_preserves_pending_and_idle_wait_exceptions() {
        for (now, due, expected) in [(9, 10, true), (10, 10, false), (11, 10, false)] {
            assert_eq!(before_due(now, due), expected, "now={now} due={due}");
        }
        for (pending, waiting, expected) in [
            (false, false, false),
            (false, true, true),
            (true, false, false),
            (true, true, false),
        ] {
            assert_eq!(idle_wait_blocks(pending, waiting), expected);
        }
    }

    #[test]
    fn identity_reset_distinguishes_restart_new_input_and_pending_match() {
        for (generation, input, pending_match, expected) in [
            (false, false, false, false),
            (true, false, false, true),
            (false, true, false, true),
            (false, true, true, false),
            (true, true, true, true),
        ] {
            assert_eq!(reset_identity(generation, input, pending_match), expected);
        }
    }

    #[test]
    fn generation_reset_preserves_only_the_blind_spacing_and_answer_guard() {
        let mut old = State::default();
        old.auto.sent_at = 123;
        old.sent_for = Some("digest".into());
        old.attempts = 3;
        old.pending = Some("key".into());

        for (generation_changed, sent_at, sent_for) in
            [(true, 123, Some("digest")), (false, 0, None)]
        {
            let next = reset_state(&old, generation_changed);
            assert_eq!(next.auto.sent_at, sent_at);
            assert_eq!(next.sent_for.as_deref(), sent_for);
            assert_eq!(next.attempts, 0);
            assert!(next.pending.is_none());
        }
    }

    #[test]
    fn sample_fallback_keeps_the_three_failure_history_threshold_and_cap() {
        for (before, expected_failures, choice) in
            [(0, 1, 0), (1, 2, 0), (2, 3, 1), (9, 10, 1), (10, 10, 1)]
        {
            let result = sample_value(None, false, before, Some("receipt"), None);
            assert_eq!(result.failures, expected_failures);
            match (choice, result.choice) {
                (0, SampleChoice::Unavailable) => {}
                (1, SampleChoice::NeedHistory(key)) => assert_eq!(key, "receipt"),
                _ => panic!("unexpected sample fallback at failure {before}"),
            }
        }
    }

    #[test]
    fn sample_fallback_uses_bound_snapshot_without_incrementing_failures() {
        let value = serde_json::json!({"status":"running"});
        let result = sample_value(Some(value.clone()), true, 2, None, None);
        assert_eq!(result.failures, 2);
        assert!(matches!(result.choice, SampleChoice::Use(actual) if actual == value));
    }

    #[test]
    fn sample_fallback_uses_completed_history_or_waits_when_it_is_empty() {
        let value = serde_json::json!({"status":"idle"});
        let ready = sample_value(None, false, 2, Some("receipt"), Some(&Some(value.clone())));
        assert_eq!(ready.failures, 3);
        assert!(matches!(ready.choice, SampleChoice::Use(actual) if actual == value));

        let empty = sample_value(None, false, 2, Some("receipt"), Some(&None));
        assert!(matches!(empty.choice, SampleChoice::Unavailable));

        let no_receipt = sample_value(None, false, 2, None, None);
        assert!(matches!(no_receipt.choice, SampleChoice::Unavailable));
    }

    #[test]
    fn retry_and_admission_keep_the_existing_precedence() {
        for (has_retry, idle, enabled, pending, retry, admit) in [
            (true, true, true, false, RetryDecision::RetryNow, false),
            (true, false, true, false, RetryDecision::WaitForIdle, false),
            (false, false, true, false, RetryDecision::None, false),
            (false, true, false, false, RetryDecision::None, false),
            (false, true, true, true, RetryDecision::None, false),
            (false, true, true, false, RetryDecision::None, true),
        ] {
            assert_eq!(retry_pending(has_retry, idle), retry);
            assert_eq!(admit_continuation(has_retry, idle, enabled, pending), admit);
        }
    }

    #[test]
    fn idle_only_suppresses_resume_and_watch_closely_tracks_running_or_restart() {
        for (idle_only, expected) in [(true, true), (false, false)] {
            assert_eq!(resume_only(idle_only), expected);
        }
        for (running, action, expected) in [
            (true, Action::Noop, true),
            (true, Action::Escalate, true),
            (false, Action::StopAndContinue, true),
            (false, Action::TakeSnapshot, false),
            (false, Action::Escalate, false),
            (false, Action::StartFreshChat, false),
        ] {
            assert_eq!(watch_closely(running, &action), expected);
        }
    }

    #[test]
    fn action_disposition_preserves_escalation_delivery_and_save_paths() {
        for (action, expected) in [
            (Action::Escalate, ActionDisposition::Escalate),
            (Action::StopAndContinue, ActionDisposition::Deliver),
            (Action::Noop, ActionDisposition::Save),
            (Action::TakeSnapshot, ActionDisposition::Save),
            (Action::StartFreshChat, ActionDisposition::Save),
        ] {
            assert_eq!(action_disposition(action), expected);
        }
    }
}
