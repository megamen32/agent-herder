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

/// The detection result combines adapter eligibility with receipt binding.
/// The underlying facts are supplied by the effectful shell.
pub(super) fn select_observation(
    auto: bool,
    sample: Sample<'_>,
    now: u64,
    interval: u64,
) -> Selection {
    select(auto, sample, now, interval)
}

/// A running observation is tracked only when selection explicitly requested it.
pub(super) fn track_due(running: bool, selection: Selection) -> Option<u64> {
    match (running, selection) {
        (true, Selection::Track(due)) => Some(due),
        _ => None,
    }
}

/// Text from a non-running observation is never a stall-progress sample.
pub(super) fn progress_text<'a>(running: bool, assistant: Option<&'a str>) -> Option<&'a str> {
    running.then_some(assistant).flatten()
}

/// The exact pending key eligible for ACK recovery. The store lookup remains
/// outside this function and is only performed when this candidate exists.
pub(super) fn ack_candidate<'a>(
    idle: bool,
    pending: Option<&'a str>,
    current_input_key: &str,
) -> Option<&'a str> {
    if idle {
        pending.filter(|key| *current_input_key != **key)
    } else {
        None
    }
}

/// A candidate is resumed only when the independent store lookup confirms
/// that the ACK has no delivery intent.
pub(super) fn resume_ack(candidate: Option<&str>, undelivered: bool) -> bool {
    candidate.is_some() && undelivered
}

/// The next look after a retry that is waiting for the exact turn to finish.
pub(super) fn retry_wait_due(now: u64) -> u64 {
    now.saturating_add(crate::domain::auto_continue::POLL)
}

/// A recovered ACK is checked again using the ordinary active continuation cadence.
pub(super) fn resume_due(now: u64, enabled: bool, interval: u64) -> u64 {
    now.saturating_add(delay(enabled, true, interval))
}

/// Merge the normal unreadable-sample backoff with the old-session safety floor.
pub(super) fn unavailable_due(base_due: u64, stale: bool, now: u64) -> u64 {
    if stale {
        base_due.max(now.saturating_add(park::STALE_PARK))
    } else {
        base_due
    }
}

/// The ordinary post-action cadence: active while the page is running or an
/// interrupt-and-continue was chosen, settled otherwise.
pub(super) fn action_due(
    now: u64,
    enabled: bool,
    running: bool,
    action: &Action,
    interval: u64,
) -> u64 {
    now.saturating_add(delay(enabled, watch_closely(running, action), interval))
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
    fn observation_selection_preserves_adapter_holds_and_status_rules() {
        for (harness, status, held, question, continuation, expected) in [
            (
                "chatgpt",
                Some("running"),
                false,
                false,
                false,
                Selection::Inspect,
            ),
            (
                "codex",
                Some("running"),
                false,
                false,
                false,
                Selection::Skip,
            ),
            (
                "chatgpt",
                Some("running"),
                true,
                false,
                false,
                Selection::Skip,
            ),
            (
                "chatgpt",
                Some("running"),
                false,
                true,
                false,
                Selection::Skip,
            ),
            (
                "chatgpt",
                Some("idle"),
                false,
                false,
                false,
                Selection::Defer(30),
            ),
            (
                "opencode",
                Some("running"),
                false,
                false,
                true,
                Selection::Track(20),
            ),
        ] {
            let actual = select_observation(
                true,
                Sample {
                    harness,
                    status,
                    held,
                    question,
                    pending: false,
                    continuation,
                },
                10,
                20,
            );
            assert_eq!(
                actual, expected,
                "{harness} {status:?} held={held} question={question}"
            );
        }
    }

    #[test]
    fn track_due_requires_both_running_status_and_track_selection() {
        for (running, selection, expected) in [
            (true, Selection::Track(70), Some(70)),
            (false, Selection::Track(70), None),
            (true, Selection::Inspect, None),
            (true, Selection::Skip, None),
            (false, Selection::Defer(80), None),
        ] {
            assert_eq!(track_due(running, selection), expected);
        }
    }

    #[test]
    fn progress_text_is_present_only_for_running_observations() {
        for (running, assistant, expected) in [
            (true, Some("work"), Some("work")),
            (true, None, None),
            (false, Some("finished"), None),
            (false, None, None),
        ] {
            assert_eq!(progress_text(running, assistant), expected);
        }
    }

    #[test]
    fn ack_recovery_requires_idle_pending_key_and_a_different_current_key() {
        for (idle, pending, current, expected) in [
            (true, Some("old"), "new", Some("old")),
            (true, Some("same"), "same", None),
            (true, None, "new", None),
            (false, Some("old"), "new", None),
        ] {
            assert_eq!(ack_candidate(idle, pending, current), expected);
        }
        for (candidate, undelivered, expected) in [
            (Some("key"), true, true),
            (Some("key"), false, false),
            (None, true, false),
            (None, false, false),
        ] {
            assert_eq!(resume_ack(candidate, undelivered), expected);
        }
    }

    #[test]
    fn retry_and_resume_due_keep_their_distinct_poll_cadences() {
        for now in [0, 1, 1000, u64::MAX - 10] {
            assert_eq!(
                retry_wait_due(now),
                now.saturating_add(crate::domain::auto_continue::POLL)
            );
            for (enabled, interval) in [(true, 1800), (false, 1800), (true, 10)] {
                assert_eq!(
                    resume_due(now, enabled, interval),
                    now.saturating_add(delay(enabled, true, interval))
                );
            }
        }
    }

    #[test]
    fn unavailable_due_never_shortens_the_stale_session_floor() {
        for (base, stale, now, expected) in [
            (100, false, 1000, 100),
            (100, true, 1000, 1000 + park::STALE_PARK),
            (5000, true, 1000, 5000),
            (u64::MAX, true, 1000, u64::MAX),
        ] {
            assert_eq!(unavailable_due(base, stale, now), expected);
        }
    }

    #[test]
    fn action_due_uses_active_or_settled_cadence_without_changing_action() {
        for (enabled, running, action, interval, expected_delay) in [
            (
                true,
                true,
                Action::Noop,
                1800,
                crate::domain::auto_continue::POLL,
            ),
            (
                true,
                false,
                Action::StopAndContinue,
                1800,
                crate::domain::auto_continue::POLL,
            ),
            (
                true,
                false,
                Action::TakeSnapshot,
                1800,
                crate::domain::auto_continue::SETTLED,
            ),
            (false, true, Action::StopAndContinue, 1800, 1800),
            (
                true,
                false,
                Action::Escalate,
                10,
                crate::domain::auto_continue::SETTLED,
            ),
        ] {
            assert_eq!(
                action_due(1000, enabled, running, &action, interval),
                1000 + expected_delay
            );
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
