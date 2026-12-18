use super::*;

#[test]
fn release_id_uses_main_history_not_completion_order() {
    let history = [
        Commit {
            sha: "a",
            utc_date: "2026.12.12",
        },
        Commit {
            sha: "b",
            utc_date: "2026.12.13",
        },
        Commit {
            sha: "c",
            utc_date: "2026.12.13",
        },
    ];
    assert_eq!(
        release_id(&history, "b"),
        Some(ReleaseId {
            tag: "2026.12.13-1".into(),
            height: 2
        })
    );
    assert_eq!(
        release_id(&history, "c"),
        Some(ReleaseId {
            tag: "2026.12.13-2".into(),
            height: 3
        })
    );
    assert_eq!(release_id(&history, "x"), None);
    let ten = vec![
        Commit {
            sha: "x",
            utc_date: "2026.12.13"
        };
        10
    ];
    assert_eq!(release_id(&ten, "x"), None); // ambiguous history
    let mut ten = vec![
        Commit {
            sha: "a",
            utc_date: "2026.12.13"
        };
        9
    ];
    ten.push(Commit {
        sha: "b",
        utc_date: "2026.12.13",
    });
    assert_eq!(release_id(&ten, "b").unwrap().tag, "2026.12.13-10");
}

#[test]
fn select_fails_closed_and_uses_signed_height() {
    let good = Candidate {
        sha: "new",
        height: 3,
        repo_matches: true,
        target_matches: true,
        signature_valid: true,
        stable_approved: true,
        bytes_valid: Some(true),
        descendant: Some(true),
        compatible: true,
        quarantined: false,
    };
    let input = Selection {
        paused: false,
        stable: false,
        current_sha: "old",
        current_height: 2,
        candidates: &[good],
    };
    assert_eq!(select(&input), SelectionDecision::Install("new"));
    assert_eq!(
        select(&Selection {
            paused: true,
            ..input
        }),
        SelectionDecision::Wait(SelectionReason::Paused)
    );
    let unverified = [Candidate {
        bytes_valid: None,
        ..good
    }];
    assert_eq!(
        select(&Selection {
            candidates: &unverified,
            ..input
        }),
        SelectionDecision::Verify("new")
    );
    let bad = [
        Candidate {
            signature_valid: false,
            ..good
        },
        Candidate {
            repo_matches: false,
            ..good
        },
        Candidate {
            target_matches: false,
            ..good
        },
        Candidate {
            bytes_valid: Some(false),
            ..good
        },
        Candidate {
            descendant: Some(false),
            ..good
        },
        Candidate {
            compatible: false,
            ..good
        },
        Candidate {
            quarantined: true,
            ..good
        },
        Candidate { height: 2, ..good },
        Candidate { height: 1, ..good },
        Candidate { sha: "old", ..good },
    ];
    for candidate in bad {
        assert_eq!(
            select(&Selection {
                candidates: &[candidate],
                ..input
            }),
            SelectionDecision::Wait(SelectionReason::NoEligibleRelease)
        );
    }
    let stable = [Candidate {
        stable_approved: false,
        ..good
    }];
    assert_eq!(
        select(&Selection {
            stable: true,
            candidates: &stable,
            ..input
        }),
        SelectionDecision::Wait(SelectionReason::NoEligibleRelease)
    );
    let unknown = [Candidate {
        descendant: None,
        ..good
    }];
    assert_eq!(
        select(&Selection {
            candidates: &unknown,
            ..input
        }),
        SelectionDecision::Wait(SelectionReason::UnknownAncestry)
    );
    let older = Candidate {
        sha: "older",
        height: 4,
        ..good
    };
    let newer = Candidate {
        sha: "newer",
        height: 5,
        bytes_valid: None,
        ..good
    };
    assert_eq!(
        select(&Selection {
            candidates: &[older, newer],
            ..input
        }),
        SelectionDecision::Verify("newer")
    );
    let conflict = Candidate {
        sha: "other",
        height: 3,
        ..good
    };
    assert_eq!(
        select(&Selection {
            candidates: &[good, conflict],
            ..input
        }),
        SelectionDecision::Wait(SelectionReason::ConflictingHeight)
    );
}

#[test]
fn can_restart_requires_every_fence_and_drain_fact() {
    let ready = Restart {
        paused: Some(false),
        stop: Some(false),
        lock_owned: Some(true),
        fence_current: Some(true),
        current_unchanged: Some(true),
        cgroup_known: Some(true),
        active_write: Some(false),
        callback_saved: Some(true),
        drain: Drain::Complete,
    };
    assert_eq!(can_restart(&ready), RestartDecision::Restart);
    assert_eq!(
        can_restart(&Restart {
            drain: Drain::NotStarted,
            ..ready
        }),
        RestartDecision::StartDrain
    );
    for blocked in [
        Restart {
            paused: None,
            ..ready
        },
        Restart {
            stop: Some(true),
            ..ready
        },
        Restart {
            lock_owned: Some(false),
            ..ready
        },
        Restart {
            fence_current: Some(false),
            ..ready
        },
        Restart {
            current_unchanged: Some(false),
            ..ready
        },
        Restart {
            cgroup_known: None,
            ..ready
        },
        Restart {
            active_write: Some(true),
            ..ready
        },
        Restart {
            callback_saved: None,
            ..ready
        },
        Restart {
            drain: Drain::InProgress,
            ..ready
        },
        Restart {
            drain: Drain::Expired,
            ..ready
        },
    ] {
        assert!(matches!(can_restart(&blocked), RestartDecision::Defer(_)));
    }
}

fn healthy_generation() -> Health {
    Health {
        ownership_intact: Some(true),
        rollback_failed: false,
        deadline_expired: false,
        new_pid: Some(true),
        binary_matches: Some(true),
        worker_matches: Some(true),
        config_matches: Some(true),
        mcp_healthy: Some(true),
        sessions_preserved: Some(true),
        resume: Resume::Succeeded,
        admission_closed: None,
        rollback_drain_confirmed: Some(true),
    }
}

#[test]
fn rollback_after_resume_requires_completed_drain_in_every_state() {
    for resume in [
        Resume::NotStarted,
        Resume::Pending,
        Resume::Succeeded,
        Resume::Failed,
    ] {
        for drain in [None, Some(false), Some(true)] {
            let health = Health {
                resume,
                deadline_expired: true,
                admission_closed: Some(true),
                rollback_drain_confirmed: drain,
                ..healthy_generation()
            };
            let reason = || match resume {
                Resume::Failed => HealthReason::ResumeFailed,
                _ => HealthReason::Timeout,
            };
            let expected = match drain {
                Some(true) => HealthDecision::Rollback(reason()),
                _ => HealthDecision::Stop(HealthReason::RollbackBarrierUnconfirmed),
            };
            assert_eq!(rollback_after_resume(&health, reason()), expected);
            assert_eq!(assess(&health), expected);
        }
    }
}

#[test]
fn assess_requires_new_generation_and_health_before_accepting() {
    let healthy = healthy_generation();
    assert_eq!(assess(&healthy), HealthDecision::Accept);
    assert_eq!(
        assess(&Health {
            resume: Resume::NotStarted,
            ..healthy
        }),
        HealthDecision::Resume
    );
    assert_eq!(
        assess(&Health {
            new_pid: Some(false),
            ..healthy
        }),
        HealthDecision::Wait
    );
    assert_eq!(
        assess(&Health {
            worker_matches: Some(false),
            ..healthy
        }),
        HealthDecision::Rollback(HealthReason::Unhealthy)
    );
    assert_eq!(
        assess(&Health {
            deadline_expired: true,
            new_pid: Some(false),
            ..healthy
        }),
        HealthDecision::Rollback(HealthReason::Timeout)
    );
    assert_eq!(
        assess(&Health {
            deadline_expired: true,
            resume: Resume::NotStarted,
            ..healthy
        }),
        HealthDecision::Rollback(HealthReason::Timeout)
    );
    assert_eq!(
        assess(&Health {
            resume: Resume::Failed,
            ..healthy
        }),
        HealthDecision::Rollback(HealthReason::ResumeFailed)
    );
    assert_eq!(
        assess(&Health {
            ownership_intact: None,
            ..healthy
        }),
        HealthDecision::Stop(HealthReason::OwnershipUnknown)
    );
    assert_eq!(
        assess(&Health {
            rollback_failed: true,
            ..healthy
        }),
        HealthDecision::Stop(HealthReason::RollbackFailed)
    );
}

#[test]
fn recover_never_overwrites_foreign_state_or_repeats_rollback() {
    let state = Recovery {
        ownership_intact: Some(true),
        phase: Phase::BeforeChanges,
        drain_owned: Some(true),
        rollback: Rollback::NotStarted,
    };
    assert_eq!(recover(&state), RecoveryDecision::RemoveDrain);
    assert_eq!(
        recover(&Recovery {
            drain_owned: Some(false),
            ..state
        }),
        RecoveryDecision::Continue
    );
    assert_eq!(
        recover(&Recovery {
            phase: Phase::PartiallyChanged,
            ..state
        }),
        RecoveryDecision::RestoreSnapshot
    );
    assert_eq!(
        recover(&Recovery {
            phase: Phase::Restarted,
            ..state
        }),
        RecoveryDecision::Continue
    );
    assert_eq!(
        recover(&Recovery {
            phase: Phase::PartiallyChanged,
            rollback: Rollback::Succeeded,
            ..state
        }),
        RecoveryDecision::Continue
    );
    assert_eq!(
        recover(&Recovery {
            ownership_intact: Some(false),
            ..state
        }),
        RecoveryDecision::Operator(RecoveryReason::OwnershipConflict)
    );
    assert_eq!(
        recover(&Recovery {
            ownership_intact: None,
            ..state
        }),
        RecoveryDecision::Operator(RecoveryReason::OwnershipUnknown)
    );
    assert_eq!(
        recover(&Recovery {
            rollback: Rollback::Unknown,
            ..state
        }),
        RecoveryDecision::Operator(RecoveryReason::RollbackUnknown)
    );
}
