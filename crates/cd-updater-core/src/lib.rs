//! Pure updater decisions. All evidence, including timeouts and verification, is supplied by the caller.

#[derive(Clone, Copy)]
pub struct Commit<'a> {
    pub sha: &'a str,
    pub utc_date: &'a str,
}
#[derive(Debug, PartialEq, Eq)]
pub struct ReleaseId {
    pub tag: String,
    pub height: usize,
}

/// History must be complete, in first-parent order, with dates already converted to UTC.
pub fn release_id(history: &[Commit<'_>], sha: &str) -> Option<ReleaseId> {
    let mut matches = history.iter().enumerate().filter(|(_, c)| c.sha == sha);
    let (index, commit) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let ordinal = history[..=index]
        .iter()
        .filter(|c| c.utc_date == commit.utc_date)
        .count();
    Some(ReleaseId {
        tag: format!("{}-{ordinal}", commit.utc_date),
        height: index + 1,
    })
}

#[derive(Clone, Copy)]
pub struct Candidate<'a> {
    pub sha: &'a str,
    pub height: usize,
    pub repo_matches: bool,
    pub target_matches: bool,
    pub signature_valid: bool,
    pub stable_approved: bool,
    pub bytes_valid: Option<bool>,
    pub descendant: Option<bool>,
    pub compatible: bool,
    pub quarantined: bool,
}
#[derive(Clone, Copy)]
pub struct Selection<'a> {
    pub paused: bool,
    pub stable: bool,
    pub current_sha: &'a str,
    pub current_height: usize,
    pub candidates: &'a [Candidate<'a>],
}
#[derive(Debug, PartialEq, Eq)]
pub enum SelectionReason {
    Paused,
    NoEligibleRelease,
    UnknownAncestry,
    ConflictingHeight,
}
#[derive(Debug, PartialEq, Eq)]
pub enum SelectionDecision<'a> {
    Wait(SelectionReason),
    Verify(&'a str),
    Install(&'a str),
}

pub fn select<'a>(s: &Selection<'a>) -> SelectionDecision<'a> {
    if s.paused {
        return SelectionDecision::Wait(SelectionReason::Paused);
    }
    let candidate = s
        .candidates
        .iter()
        .filter(|c| {
            c.repo_matches
                && c.target_matches
                && c.signature_valid
                && (!s.stable || c.stable_approved)
                && c.bytes_valid != Some(false)
                && c.compatible
                && !c.quarantined
                && c.sha != s.current_sha
                && c.height > s.current_height
                && c.descendant != Some(false)
        })
        .max_by_key(|c| c.height);
    match candidate {
        None => SelectionDecision::Wait(SelectionReason::NoEligibleRelease),
        Some(c)
            if s.candidates.iter().any(|other| {
                other.height == c.height
                    && other.sha != c.sha
                    && other.signature_valid
                    && other.repo_matches
                    && other.target_matches
            }) =>
        {
            SelectionDecision::Wait(SelectionReason::ConflictingHeight)
        }
        Some(c) if c.descendant.is_none() => {
            SelectionDecision::Wait(SelectionReason::UnknownAncestry)
        }
        Some(c) if c.bytes_valid.is_none() => SelectionDecision::Verify(c.sha),
        Some(c) => SelectionDecision::Install(c.sha),
    }
}

#[derive(Clone, Copy)]
pub enum Drain {
    NotStarted,
    InProgress,
    Complete,
    Expired,
}
#[derive(Clone, Copy)]
pub struct Restart {
    pub paused: Option<bool>,
    pub stop: Option<bool>,
    pub lock_owned: Option<bool>,
    pub fence_current: Option<bool>,
    pub current_unchanged: Option<bool>,
    pub cgroup_known: Option<bool>,
    pub active_write: Option<bool>,
    pub callback_saved: Option<bool>,
    pub drain: Drain,
}
#[derive(Debug, PartialEq, Eq)]
pub enum RestartReason {
    PausedOrUnknown,
    StopOrUnknown,
    Lock,
    Fence,
    CurrentChanged,
    Cgroup,
    ActiveWrite,
    Callback,
    DrainPending,
    DrainExpired,
}
#[derive(Debug, PartialEq, Eq)]
pub enum RestartDecision {
    Defer(RestartReason),
    StartDrain,
    Restart,
}

pub fn can_restart(s: &Restart) -> RestartDecision {
    use RestartReason::*;
    let reason = if s.paused != Some(false) {
        Some(PausedOrUnknown)
    } else if s.stop != Some(false) {
        Some(StopOrUnknown)
    } else if s.lock_owned != Some(true) {
        Some(Lock)
    } else if s.fence_current != Some(true) {
        Some(Fence)
    } else if s.current_unchanged != Some(true) {
        Some(CurrentChanged)
    } else if s.cgroup_known != Some(true) {
        Some(Cgroup)
    } else {
        None
    };
    if let Some(reason) = reason {
        return RestartDecision::Defer(reason);
    }
    match s.drain {
        Drain::NotStarted => RestartDecision::StartDrain,
        Drain::InProgress => RestartDecision::Defer(DrainPending),
        Drain::Expired => RestartDecision::Defer(DrainExpired),
        Drain::Complete if s.active_write != Some(false) => RestartDecision::Defer(ActiveWrite),
        Drain::Complete if s.callback_saved != Some(true) => RestartDecision::Defer(Callback),
        Drain::Complete => RestartDecision::Restart,
    }
}

#[derive(Clone, Copy)]
pub enum Resume {
    NotStarted,
    Pending,
    Succeeded,
    Failed,
}
#[derive(Clone, Copy)]
pub struct Health {
    pub ownership_intact: Option<bool>,
    pub rollback_failed: bool,
    /// The caller observed this health snapshot after the confirmation deadline.
    pub deadline_expired: bool,
    pub new_pid: Option<bool>,
    pub binary_matches: Option<bool>,
    pub worker_matches: Option<bool>,
    pub config_matches: Option<bool>,
    pub mcp_healthy: Option<bool>,
    pub sessions_preserved: Option<bool>,
    pub resume: Resume,
    pub admission_closed: Option<bool>,
    pub rollback_drain_confirmed: Option<bool>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum HealthReason {
    OwnershipConflict,
    OwnershipUnknown,
    RollbackFailed,
    Timeout,
    Unhealthy,
    ResumeFailed,
    RollbackBarrierUnconfirmed,
}
#[derive(Debug, PartialEq, Eq)]
pub enum HealthDecision {
    Wait,
    Resume,
    Accept,
    Rollback(HealthReason),
    Stop(HealthReason),
}

fn rollback_after_resume(s: &Health, reason: HealthReason) -> HealthDecision {
    if s.admission_closed != Some(true) && s.rollback_drain_confirmed != Some(true) {
        HealthDecision::Stop(HealthReason::RollbackBarrierUnconfirmed)
    } else {
        HealthDecision::Rollback(reason)
    }
}

pub fn assess(s: &Health) -> HealthDecision {
    use HealthReason::*;
    if s.ownership_intact != Some(true) {
        return HealthDecision::Stop(if s.ownership_intact == Some(false) {
            OwnershipConflict
        } else {
            OwnershipUnknown
        });
    }
    if s.rollback_failed {
        return HealthDecision::Stop(RollbackFailed);
    }
    if matches!(s.resume, Resume::Failed) {
        return rollback_after_resume(s, ResumeFailed);
    }
    if s.deadline_expired {
        return rollback_after_resume(s, Timeout);
    }
    let checks = [
        s.new_pid,
        s.binary_matches,
        s.worker_matches,
        s.config_matches,
        s.mcp_healthy,
        s.sessions_preserved,
    ];
    if checks[1..].contains(&Some(false)) {
        return rollback_after_resume(s, Unhealthy);
    }
    if checks.contains(&None)
        || checks.contains(&Some(false))
        || matches!(s.resume, Resume::Pending)
    {
        return if s.deadline_expired {
            rollback_after_resume(s, Timeout)
        } else {
            HealthDecision::Wait
        };
    }
    match s.resume {
        Resume::NotStarted => HealthDecision::Resume,
        Resume::Succeeded => HealthDecision::Accept,
        _ => unreachable!(),
    }
}

#[derive(Clone, Copy)]
pub enum Phase {
    BeforeChanges,
    PartiallyChanged,
    Restarted,
}
#[derive(Clone, Copy)]
pub enum Rollback {
    NotStarted,
    Succeeded,
    Failed,
    Unknown,
}
#[derive(Clone, Copy)]
pub struct Recovery {
    pub ownership_intact: Option<bool>,
    pub phase: Phase,
    pub drain_owned: Option<bool>,
    pub rollback: Rollback,
}
#[derive(Debug, PartialEq, Eq)]
pub enum RecoveryReason {
    OwnershipConflict,
    OwnershipUnknown,
    RollbackUnknown,
    RollbackFailed,
    DrainUnknown,
}
#[derive(Debug, PartialEq, Eq)]
pub enum RecoveryDecision {
    Continue,
    RemoveDrain,
    RestoreSnapshot,
    Operator(RecoveryReason),
}

pub fn recover(s: &Recovery) -> RecoveryDecision {
    if s.ownership_intact != Some(true) {
        return RecoveryDecision::Operator(if s.ownership_intact == Some(false) {
            RecoveryReason::OwnershipConflict
        } else {
            RecoveryReason::OwnershipUnknown
        });
    }
    match s.rollback {
        Rollback::Unknown => return RecoveryDecision::Operator(RecoveryReason::RollbackUnknown),
        Rollback::Failed => return RecoveryDecision::Operator(RecoveryReason::RollbackFailed),
        Rollback::Succeeded => return RecoveryDecision::Continue,
        Rollback::NotStarted => {}
    }
    match s.phase {
        Phase::PartiallyChanged => RecoveryDecision::RestoreSnapshot,
        Phase::Restarted => RecoveryDecision::Continue,
        Phase::BeforeChanges => match s.drain_owned {
            Some(true) => RecoveryDecision::RemoveDrain,
            Some(false) => RecoveryDecision::Continue,
            None => RecoveryDecision::Operator(RecoveryReason::DrainUnknown),
        },
    }
}

#[cfg(test)]
mod tests;
