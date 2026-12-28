use super::*;

#[test]
fn stop_signal_os_mapping_table() {
    for (signal, expected) in [
        (StopSignal::Term, libc::SIGTERM),
        (StopSignal::Kill, libc::SIGKILL),
    ] {
        assert_eq!(signal.as_os_signal(), expected, "{signal:?}");
    }
}

#[test]
fn supervision_decision_table() {
    use SupervisionAction::*;
    let passed = HookObservation::Passed;
    let unobserved = HookObservation::NotObserved;
    let failed = HookObservation::Failed {
        reason: CompletionReason::StoragePressure,
        detail: "disk floor".into(),
    };
    let previous = (CompletionReason::Cancelled, 1_000, "previous stop".into());
    let steady = SupervisionFacts {
        stop: None,
        isolation_failure: None,
        capture_failure: None,
        root_exited: false,
        root_observed: true,
        kernel_tree_empty: None,
        members_empty: Some(false),
        heartbeat_applied: true,
        last_saved_ms: 1_000,
        hook: &passed,
        cancellation_requested: Some(false),
        deadline_ms: None,
        stop_grace_ms: 100,
    };
    let expected = |action, stop| SupervisionDecision { action, stop };
    let stopped = |reason, since, detail: &str| Some((reason, since, detail.to_owned()));
    let mut cases = vec![
        (
            "observe a running root before its tree",
            1_000,
            SupervisionFacts {
                root_observed: false,
                members_empty: None,
                heartbeat_applied: false,
                hook: &unobserved,
                cancellation_requested: None,
                ..steady
            },
            expected(ObserveRoot, None),
        ),
        (
            "known root exit needs a kernel proof",
            1_000,
            SupervisionFacts {
                root_exited: true,
                root_observed: false,
                members_empty: None,
                ..steady
            },
            expected(ObserveKernelTree, None),
        ),
        (
            "live root still requires descendant observation",
            1_000,
            SupervisionFacts {
                members_empty: None,
                ..steady
            },
            expected(ObserveMembers, None),
        ),
        (
            "members follow the kernel observation",
            1_000,
            SupervisionFacts {
                root_exited: true,
                kernel_tree_empty: Some(false),
                members_empty: None,
                ..steady
            },
            expected(ObserveMembers, None),
        ),
        (
            "empty enumeration alone is not completion",
            1_000,
            SupervisionFacts {
                root_exited: true,
                kernel_tree_empty: Some(false),
                members_empty: Some(true),
                ..steady
            },
            expected(Continue, None),
        ),
        (
            "kernel proof does not hide an observed member",
            1_000,
            SupervisionFacts {
                root_exited: true,
                kernel_tree_empty: Some(true),
                ..steady
            },
            expected(Continue, None),
        ),
        (
            "completion still requires root exit",
            1_000,
            SupervisionFacts {
                kernel_tree_empty: Some(true),
                members_empty: Some(true),
                ..steady
            },
            expected(Continue, None),
        ),
        (
            "completion precedes fresh hook cancel and deadline",
            1_000,
            SupervisionFacts {
                root_exited: true,
                kernel_tree_empty: Some(true),
                members_empty: Some(true),
                heartbeat_applied: false,
                hook: &unobserved,
                cancellation_requested: None,
                deadline_ms: Some(0),
                ..steady
            },
            expected(CompleteTree, None),
        ),
        (
            "completion preserves an existing stop",
            1_000,
            SupervisionFacts {
                stop: Some(&previous),
                root_exited: true,
                kernel_tree_empty: Some(true),
                members_empty: Some(true),
                ..steady
            },
            expected(CompleteTree, Some(previous.clone())),
        ),
        (
            "existing stop wins over every later cause",
            1_050,
            SupervisionFacts {
                stop: Some(&previous),
                isolation_failure: Some("isolation"),
                capture_failure: Some("capture"),
                hook: &failed,
                cancellation_requested: Some(true),
                deadline_ms: Some(0),
                ..steady
            },
            expected(Signal(StopSignal::Term), Some(previous.clone())),
        ),
        (
            "isolation error precedes capture error",
            1_000,
            SupervisionFacts {
                isolation_failure: Some("isolation"),
                capture_failure: Some("capture"),
                ..steady
            },
            expected(
                Signal(StopSignal::Term),
                stopped(CompletionReason::ObservationLost, 1_000, "isolation"),
            ),
        ),
        (
            "capture failure precedes hook failure",
            1_000,
            SupervisionFacts {
                capture_failure: Some("capture"),
                hook: &failed,
                ..steady
            },
            expected(
                Signal(StopSignal::Term),
                stopped(CompletionReason::ObservationLost, 1_000, "capture"),
            ),
        ),
        (
            "capture failure is observation lost",
            1_000,
            SupervisionFacts {
                capture_failure: Some("capture"),
                ..steady
            },
            expected(
                Signal(StopSignal::Term),
                stopped(CompletionReason::ObservationLost, 1_000, "capture"),
            ),
        ),
        (
            "hook is observed before cancellation",
            1_000,
            SupervisionFacts {
                hook: &unobserved,
                cancellation_requested: None,
                deadline_ms: Some(0),
                ..steady
            },
            expected(ObserveHook, None),
        ),
        (
            "typed hook reason is retained before cancellation",
            1_000,
            SupervisionFacts {
                hook: &failed,
                cancellation_requested: Some(true),
                ..steady
            },
            expected(
                Signal(StopSignal::Term),
                stopped(CompletionReason::StoragePressure, 1_000, "disk floor"),
            ),
        ),
        (
            "hook error precedes deadline",
            1_000,
            SupervisionFacts {
                hook: &failed,
                deadline_ms: Some(0),
                ..steady
            },
            expected(
                Signal(StopSignal::Term),
                stopped(CompletionReason::StoragePressure, 1_000, "disk floor"),
            ),
        ),
        (
            "cancellation is read even at an expired deadline",
            1_000,
            SupervisionFacts {
                cancellation_requested: None,
                deadline_ms: Some(0),
                ..steady
            },
            expected(ObserveCancellation, None),
        ),
        (
            "cancellation precedes deadline",
            1_000,
            SupervisionFacts {
                cancellation_requested: Some(true),
                deadline_ms: Some(0),
                ..steady
            },
            expected(
                Signal(StopSignal::Term),
                stopped(
                    CompletionReason::Cancelled,
                    1_000,
                    "execution cancellation requested",
                ),
            ),
        ),
        (
            "no stop continues supervision",
            1_000,
            steady,
            expected(Continue, None),
        ),
        (
            "completion retains the first observation failure",
            1_000,
            SupervisionFacts {
                root_exited: true,
                kernel_tree_empty: Some(true),
                members_empty: Some(true),
                isolation_failure: Some("isolation"),
                ..steady
            },
            expected(
                CompleteTree,
                stopped(CompletionReason::ObservationLost, 1_000, "isolation"),
            ),
        ),
        (
            "stopping still applies heartbeat before signaling",
            1_000,
            SupervisionFacts {
                stop: Some(&previous),
                heartbeat_applied: false,
                last_saved_ms: 0,
                ..steady
            },
            expected(RecordHeartbeat { persist: true }, Some(previous.clone())),
        ),
        (
            "observation failure still observes root before signaling",
            1_000,
            SupervisionFacts {
                isolation_failure: Some("isolation"),
                root_observed: false,
                members_empty: None,
                ..steady
            },
            expected(
                ObserveRoot,
                stopped(CompletionReason::ObservationLost, 1_000, "isolation"),
            ),
        ),
        (
            "an existing stop still obtains the kernel proof",
            1_000,
            SupervisionFacts {
                stop: Some(&previous),
                root_exited: true,
                ..steady
            },
            expected(ObserveKernelTree, Some(previous.clone())),
        ),
    ];
    for (name, now, persist) in [
        ("heartbeat before boundary", 1_499, false),
        ("heartbeat at boundary", 1_500, true),
        ("heartbeat after boundary", 1_501, true),
    ] {
        cases.push((
            name,
            now,
            SupervisionFacts {
                heartbeat_applied: false,
                ..steady
            },
            expected(RecordHeartbeat { persist }, None),
        ));
    }
    for (name, now, signal) in [
        ("before grace sends term", 1_099, StopSignal::Term),
        ("at grace sends kill", 1_100, StopSignal::Kill),
        ("after grace sends kill", 1_101, StopSignal::Kill),
    ] {
        cases.push((
            name,
            now,
            SupervisionFacts {
                stop: Some(&previous),
                ..steady
            },
            expected(Signal(signal), Some(previous.clone())),
        ));
    }
    cases.push((
        "zero grace kills immediately",
        1_000,
        SupervisionFacts {
            stop: Some(&previous),
            stop_grace_ms: 0,
            ..steady
        },
        expected(Signal(StopSignal::Kill), Some(previous.clone())),
    ));
    cases.push((
        "clock rollback saturates grace elapsed time",
        900,
        SupervisionFacts {
            stop: Some(&previous),
            ..steady
        },
        expected(Signal(StopSignal::Term), Some(previous.clone())),
    ));
    for (name, now, expired) in [
        ("before deadline continues", 999, false),
        ("at deadline stops", 1_000, true),
        ("after deadline stops", 1_001, true),
    ] {
        cases.push((
            name,
            now,
            SupervisionFacts {
                deadline_ms: Some(1_000),
                ..steady
            },
            if expired {
                expected(
                    Signal(StopSignal::Term),
                    stopped(
                        CompletionReason::TimedOut,
                        now,
                        "absolute execution deadline reached",
                    ),
                )
            } else {
                expected(Continue, None)
            },
        ));
    }
    for (name, now, facts, expected) in cases {
        assert_eq!(supervision_decision(now, facts), expected, "{name}");
    }
}

#[test]
fn native_capture_failure_preserves_a_confirmed_stop_reason() {
    for reason in [
        CompletionReason::TimedOut,
        CompletionReason::Cancelled,
        CompletionReason::LeaseLost,
    ] {
        let result = capture_failure_stop(
            Some((reason, 10, "stop proven".into())),
            20,
            "sync failed".into(),
        );
        assert_eq!((result.0, result.1), (reason, 10));
        assert!(result.2.contains("sync failed"));
    }
    assert_eq!(
        capture_failure_stop(None, 20, "sync failed".into()).0,
        CompletionReason::ObservationLost
    );
}
