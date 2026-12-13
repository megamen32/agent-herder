use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Continue,
    Cancelled,
    TimeoutWall,
    TimeoutSilence,
}

pub(super) struct Policy {
    pub wall: Duration,
    pub silence: Duration,
}

pub(super) const POLICY: Policy = Policy {
    wall: Duration::from_secs(1200),
    silence: Duration::from_secs(120),
};

pub(super) fn decide(elapsed: Duration, silence: Duration, cancelled: bool, policy: &Policy) -> Decision {
    if cancelled {
        Decision::Cancelled
    } else if elapsed >= policy.wall {
        Decision::TimeoutWall
    } else if silence >= policy.silence {
        Decision::TimeoutSilence
    } else {
        Decision::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_preview_boundaries() {
        use super::super::job::preview;
        for (line, expected) in [
            ("", None),
            ("Initializing agent", None),
            ("session: abc", None),
            (" -_== ", None),
            (" token=abc ", Some("[redacted]")),
            (" working ", Some("working")),
        ] {
            assert_eq!(preview(line).as_deref(), expected, "{line:?}");
        }
        assert_eq!(preview(&"x".repeat(501)).unwrap().len(), 500);
    }

    #[test]
    fn decisions_follow_priority_and_boundaries() {
        let s = Duration::from_secs;
        for (elapsed, silence, cancelled, expected) in [
            (0, 0, false, Decision::Continue),
            (1199, 119, false, Decision::Continue),
            (1200, 0, false, Decision::TimeoutWall),
            (0, 120, false, Decision::TimeoutSilence),
            (1200, 120, false, Decision::TimeoutWall),
            (1200, 120, true, Decision::Cancelled),
        ] {
            assert_eq!(decide(s(elapsed), s(silence), cancelled, &POLICY), expected);
        }
    }
}
