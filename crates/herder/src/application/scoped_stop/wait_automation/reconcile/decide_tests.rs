use super::*;
use crate::application::scoped_stop::wait_sources::{NativeTurn, NativeTurnStatus};

fn turn(id: &str, status: NativeTurnStatus) -> NativeTurn {
    NativeTurn {
        turn_id: id.into(),
        status,
        last_assistant: None,
        failure: None,
    }
}

#[test]
fn continuation_failure_preserves_phase_cloud_and_capability_conditions() {
    let cases = [
        ("armed", false, false, true),
        ("armed", false, true, false),
        ("armed", true, false, false),
        ("dispatching", false, false, false),
        ("confirmed", false, false, false),
        ("failed", false, false, false),
    ];
    for (phase, cloud, supported, expected) in cases {
        assert_eq!(
            continuation_unsupported(phase, cloud, supported),
            expected,
            "{phase} cloud={cloud} supported={supported}"
        );
    }
}

#[test]
fn validation_errors_cancel_only_the_three_existing_stop_conditions() {
    let cases = [
        ("human_stop_active", true),
        ("human_stop_generation_changed", true),
        ("session_binding_changed", true),
        ("unauthorized", false),
        ("scope_unavailable", false),
        ("session_unavailable", false),
        ("store_unavailable", false),
    ];
    for (code, expected) in cases {
        assert_eq!(cancel_validation_error(code), expected, "{code}");
    }
}

#[test]
fn recovery_marks_unknown_only_for_the_exact_unknown_phase() {
    let cases = [
        ("delivery_unknown", true),
        ("armed", false),
        ("dispatching", false),
        ("confirmed", false),
        ("rejected", false),
        ("failed", false),
        ("", false),
    ];
    for (phase, expected) in cases {
        assert_eq!(unknown_recovery(phase), expected, "{phase}");
    }
}

#[test]
fn dependency_selection_preserves_pinned_successor_and_baseline_fallback() {
    let old = turn("old", NativeTurnStatus::Completed);
    let pinned = turn("pinned", NativeTurnStatus::Running);
    let cases = [
        (
            false,
            Some(&pinned),
            Some(&old),
            DependencyTurnSelection::Registered,
        ),
        (
            true,
            Some(&pinned),
            Some(&old),
            DependencyTurnSelection::Pinned(pinned.clone()),
        ),
        (
            true,
            None,
            Some(&old),
            DependencyTurnSelection::Successor("old".into()),
        ),
        (true, None, None, DependencyTurnSelection::Registered),
    ];
    for (next, selected, baseline, expected) in cases {
        assert_eq!(
            dependency_turn_selection(next, selected, baseline),
            expected
        );
    }
}

#[test]
fn dependency_waiting_text_preserves_both_existing_messages() {
    assert_eq!(
        dependency_waiting_message(true),
        "waiting for next native turn"
    );
    assert_eq!(
        dependency_waiting_message(false),
        "waiting for the registered turn to complete"
    );
}

#[test]
fn delivery_no_effect_requires_the_exact_none_value() {
    let none = json!("none");
    let other = json!("queued");
    let cases = [(Some(&none), true), (Some(&other), false), (None, false)];
    for (effect, expected) in cases {
        assert_eq!(delivery_has_no_effect(effect), expected);
    }
}

#[test]
fn completion_timestamp_is_written_only_for_confirmed_or_rejected_without_one() {
    let cases = [
        ("confirmed", None, true),
        ("rejected", None, true),
        ("armed", None, false),
        ("dispatching", None, false),
        ("delivery_unknown", None, false),
        ("failed", None, false),
        ("confirmed", Some("existing"), false),
        ("rejected", Some("existing"), false),
    ];
    for (phase, completed_at, expected) in cases {
        assert_eq!(
            needs_completion_timestamp(phase, completed_at),
            expected,
            "{phase} completed_at={completed_at:?}"
        );
    }
}

#[test]
fn cloud_send_result_preserves_confirmed_failed_and_unconfirmed_outcomes() {
    use CloudSendDecision as D;
    let cases = [
        (true, None, D::Confirmed),
        (false, Some("cloud_sender_unreachable"), D::Failed),
        (false, Some("other_cloud_error"), D::Failed),
        (false, None, D::Unconfirmed),
    ];
    for (confirmed, error_code, expected) in cases {
        assert_eq!(cloud_send_decision(confirmed, error_code), expected);
    }
}

#[test]
fn reconcile_trigger_preserves_timer_precedence_and_session_completion_routing() {
    use ReconcileTrigger as T;
    let cases = [
        (true, "timer", T::Timer),
        (true, "session_completion", T::Timer),
        (false, "session_completion", T::SessionCompletion),
        (false, "file", T::ExternalObservation),
        (false, "url", T::ExternalObservation),
        (false, "workflow_run", T::ExternalObservation),
        (false, "cron", T::ExternalObservation),
        (false, "webhook", T::ExternalObservation),
    ];
    for (has_due, kind, expected) in cases {
        assert_eq!(reconcile_trigger(has_due, kind), expected);
    }
}

#[test]
fn dependency_update_combines_pin_and_completion_without_losing_either_fact() {
    use DependencyUpdate as U;
    let old_done = turn("old", NativeTurnStatus::Completed);
    let old_running = turn("old", NativeTurnStatus::Running);
    let same_done = turn("old", NativeTurnStatus::Completed);
    let next_running = turn("next", NativeTurnStatus::Running);
    let next_done = turn("next", NativeTurnStatus::Completed);
    let cases = [
        (true, Some(&old_done), &same_done, U::Waiting),
        (true, Some(&old_done), &next_running, U::PinnedAndWaiting),
        (true, Some(&old_done), &next_done, U::PinnedAndCompleted),
        (false, Some(&old_running), &same_done, U::Completed),
        (false, Some(&old_running), &next_done, U::Waiting),
        (false, None, &next_running, U::Waiting),
        (false, None, &next_done, U::Completed),
    ];
    for (next, baseline, observed, expected) in cases {
        assert_eq!(dependency_update(next, baseline, observed), expected);
    }
}

#[test]
fn cloud_failure_phase_preserves_the_single_retryable_error_code() {
    let cases = [
        ("cloud_sender_unreachable", "armed"),
        ("cloud_send_failed", "delivery_unknown"),
        ("rate_limited", "delivery_unknown"),
        ("", "delivery_unknown"),
    ];
    for (code, expected) in cases {
        let error = crate::application::completion::ParentSinkError::unknown(code);
        assert_eq!(cloud_failure_phase(&error), expected, "{code}");
    }
}

#[test]
fn every_terminal_native_status_counts_as_completion_but_running_does_not() {
    let baseline = turn("baseline", NativeTurnStatus::Running);
    let cases = [
        (NativeTurnStatus::Running, DependencyUpdate::Waiting),
        (NativeTurnStatus::Completed, DependencyUpdate::Completed),
        (NativeTurnStatus::Failed, DependencyUpdate::Completed),
        (NativeTurnStatus::Interrupted, DependencyUpdate::Completed),
        (NativeTurnStatus::Cancelled, DependencyUpdate::Completed),
    ];
    for (status, expected) in cases {
        let observed = turn("baseline", status);
        assert_eq!(
            dependency_update(false, Some(&baseline), &observed),
            expected
        );
    }
}
