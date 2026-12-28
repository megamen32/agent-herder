//! Pure scan and candidate decisions for native session recovery. No I/O.

use crate::domain::address::SessionRef;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecoveryScanSource {
    Native,
    Cohort,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecoveryScanDeadline {
    Halfway,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RecoveryScanStep {
    pub(super) source: RecoveryScanSource,
    pub(super) deadline: RecoveryScanDeadline,
    pub(super) start_limit: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RecoveryScanPlan {
    NativeOnly {
        start_limit: u32,
    },
    Split {
        first: RecoveryScanStep,
        second: RecoveryScanStep,
        next_native_first: bool,
    },
}

pub(super) fn recovery_scan_plan(
    has_cohort: bool,
    native_first: bool,
    start_limit: u32,
) -> RecoveryScanPlan {
    if !has_cohort {
        return RecoveryScanPlan::NativeOnly { start_limit };
    }
    let native_limit = start_limit / 2;
    let cohort_limit = start_limit - native_limit;
    let (first_source, first_limit, second_source, second_limit) = if native_first {
        (
            RecoveryScanSource::Native,
            native_limit,
            RecoveryScanSource::Cohort,
            cohort_limit,
        )
    } else {
        (
            RecoveryScanSource::Cohort,
            cohort_limit,
            RecoveryScanSource::Native,
            native_limit,
        )
    };
    RecoveryScanPlan::Split {
        first: RecoveryScanStep {
            source: first_source,
            deadline: RecoveryScanDeadline::Halfway,
            start_limit: first_limit,
        },
        second: RecoveryScanStep {
            source: second_source,
            deadline: RecoveryScanDeadline::End,
            start_limit: second_limit,
        },
        next_native_first: !native_first,
    }
}

pub(super) enum RecoveryCandidateFacts {
    SourceInstance {
        matches: bool,
    },
    SourceHarness {
        matches: bool,
    },
    Owner {
        owned: bool,
    },
    Budget {
        remaining: Duration,
        starts: u32,
        start_limit: u32,
    },
    Registered(Option<SessionRef>),
    Binding(Option<SessionRef>),
    AncestorInstance {
        matches: bool,
    },
    AncestorBinding {
        exists: bool,
    },
    RegistrationOwner {
        owned: bool,
    },
    RegistrationHold {
        held: bool,
    },
    NativeMembership {
        in_cohort: bool,
    },
    NativeRecency {
        is_recent: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RecoveryCandidateDecision {
    Continue,
    Skip,
    Stop,
    Recover(SessionRef),
    Register,
    Invalid,
    Unavailable,
}

pub(super) fn recovery_candidate_decision(
    facts: RecoveryCandidateFacts,
) -> RecoveryCandidateDecision {
    use RecoveryCandidateDecision as D;
    match facts {
        RecoveryCandidateFacts::SourceInstance { matches }
        | RecoveryCandidateFacts::SourceHarness { matches }
        | RecoveryCandidateFacts::NativeRecency { is_recent: matches } => {
            if matches {
                D::Continue
            } else {
                D::Skip
            }
        }
        RecoveryCandidateFacts::Owner { owned } => {
            if owned {
                D::Continue
            } else {
                D::Skip
            }
        }
        RecoveryCandidateFacts::Budget {
            remaining,
            starts,
            start_limit,
        } => {
            if remaining.is_zero() || starts >= start_limit {
                D::Stop
            } else {
                D::Continue
            }
        }
        RecoveryCandidateFacts::Registered(session) | RecoveryCandidateFacts::Binding(session) => {
            session.map_or(D::Continue, D::Recover)
        }
        RecoveryCandidateFacts::AncestorInstance { matches } => {
            if matches {
                D::Continue
            } else {
                D::Invalid
            }
        }
        RecoveryCandidateFacts::AncestorBinding { exists } => {
            if exists {
                D::Continue
            } else {
                D::Register
            }
        }
        RecoveryCandidateFacts::RegistrationOwner { owned } => {
            if owned {
                D::Continue
            } else {
                D::Unavailable
            }
        }
        RecoveryCandidateFacts::RegistrationHold { held } => {
            if held {
                D::Unavailable
            } else {
                D::Register
            }
        }
        RecoveryCandidateFacts::NativeMembership { in_cohort } => {
            if in_cohort {
                D::Skip
            } else {
                D::Continue
            }
        }
    }
}
