use cd_updater_core::{
    assess, recover, Health, HealthDecision, HealthReason, Phase, Recovery, RecoveryDecision,
    RecoveryReason, Resume, Rollback,
};

#[test]
fn failed_rollback_requires_operator_after_restart() {
    let state = Recovery {
        ownership_intact: Some(true),
        phase: Phase::PartiallyChanged,
        drain_owned: Some(true),
        rollback: Rollback::Failed,
    };
    assert_eq!(
        recover(&state),
        RecoveryDecision::Operator(RecoveryReason::RollbackFailed)
    );
}

#[test]
fn late_healthy_observation_cannot_accept_release() {
    let health = Health {
        ownership_intact: Some(true),
        rollback_failed: false,
        deadline_expired: true,
        new_pid: Some(true),
        binary_matches: Some(true),
        worker_matches: Some(true),
        config_matches: Some(true),
        mcp_healthy: Some(true),
        sessions_preserved: Some(true),
        resume: Resume::Succeeded,
        admission_closed: None,
        rollback_drain_confirmed: Some(true),
    };
    assert_eq!(
        assess(&health),
        HealthDecision::Rollback(HealthReason::Timeout)
    );
}

#[test]
fn pending_resume_after_deadline_never_authorizes_rollback_without_barrier() {
    let health = Health {
        ownership_intact: Some(true),
        rollback_failed: false,
        deadline_expired: true,
        new_pid: Some(true),
        binary_matches: Some(true),
        worker_matches: Some(true),
        config_matches: Some(true),
        mcp_healthy: Some(true),
        sessions_preserved: Some(true),
        resume: Resume::Pending,
        admission_closed: None,
        rollback_drain_confirmed: None,
    };
    assert_eq!(
        assess(&health),
        HealthDecision::Stop(HealthReason::RollbackBarrierUnconfirmed)
    );
    let drained = Health {
        rollback_drain_confirmed: Some(true),
        ..health
    };
    assert_eq!(
        assess(&drained),
        HealthDecision::Rollback(HealthReason::Timeout)
    );
}

#[test]
fn failed_resume_with_unknown_admission_requires_confirmed_drain() {
    let health = Health {
        ownership_intact: Some(true),
        rollback_failed: false,
        deadline_expired: false,
        new_pid: Some(true),
        binary_matches: Some(true),
        worker_matches: Some(true),
        config_matches: Some(true),
        mcp_healthy: Some(true),
        sessions_preserved: Some(true),
        resume: Resume::Failed,
        admission_closed: None,
        rollback_drain_confirmed: None,
    };
    assert_eq!(
        assess(&health),
        HealthDecision::Stop(HealthReason::RollbackBarrierUnconfirmed)
    );
    let closed = Health {
        admission_closed: Some(true),
        ..health
    };
    assert_eq!(
        assess(&closed),
        HealthDecision::Stop(HealthReason::RollbackBarrierUnconfirmed)
    );
    let drained = Health {
        rollback_drain_confirmed: Some(true),
        ..closed
    };
    assert_eq!(
        assess(&drained),
        HealthDecision::Rollback(HealthReason::ResumeFailed)
    );
}
