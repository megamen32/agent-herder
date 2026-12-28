//! Automatic escalation only. An explicit request and a stored answer are not retries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Risk {
    Routine,
    Secret,
    Permission,
    DataLoss,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Ask,
    WarnAndContinue,
}

pub fn policy(risk: Risk) -> Decision {
    match risk {
        Risk::Secret | Risk::Permission | Risk::DataLoss => Decision::Ask,
        Risk::Routine => Decision::WarnAndContinue,
    }
}

/// Only static reason codes go to stderr, never a draft, answer or provider handle.
pub fn warn(code: &'static str) {
    if policy(Risk::Routine) == Decision::WarnAndContinue {
        crate::application::log_queue::line(format!("WARN escalation: {code}; continuing without owner input"));
    }
}

#[test]
fn only_protected_decisions_interrupt_work() {
    use Decision::*;
    use Risk::*;
    for (risk, expected) in [
        (Secret, Ask),
        (Permission, Ask),
        (DataLoss, Ask),
        (Routine, WarnAndContinue),
    ] {
        assert_eq!(policy(risk), expected);
    }
}
