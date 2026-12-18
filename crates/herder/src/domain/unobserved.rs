//! Pure decision for a stall check whose page snapshot stays unavailable.
//! Without a snapshot the watchdog cannot read the answer. It continues a
//! finished turn it watched, with a warning, or asks a person once. Callers
//! keep the continuation budget and the debounce fences.
use super::stall_watchdog::Status;

/// Checks in a row without a usable snapshot before the watchdog stops waiting for one.
pub const LIMIT: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Look again on the ordinary backoff.
    Wait,
    /// The turn finished and is ours: send the next step, with a warning.
    Continue,
    /// A person decides, once: the state is unknown or the budget is spent.
    Ask,
}

/// `skips` counts the checks in a row without a usable snapshot, this one included.
/// `status` is the activity the browser still reported. `actionable` says the
/// session is ours to continue: enabled, watched since its input, nothing pending.
/// `continued` counts the continuations already sent, `max` is the limit.
pub fn decide(skips: u32, status: Status, actionable: bool, continued: u32, max: u32) -> Decision {
    use Decision::*;
    if skips < LIMIT || !actionable {
        return Wait;
    }
    match status {
        Status::Working => Wait,
        Status::Idle if continued < max => Continue,
        Status::Idle | Status::Done | Status::Unknown => Ask,
    }
}

/// Checks in a row that could not read a snapshot: those that did reach the
/// page and found none, plus those that never got the write gate at all.
pub fn skips(unavailable: u32, busy: u32) -> u32 {
    unavailable.saturating_add(busy).min(CAP)
}

/// Keeps the sum within the caller's own failure cap.
const CAP: u32 = 10;

/// The activity an observation reports; anything else cannot be trusted as finished.
pub fn observed(raw: Option<&str>) -> Status {
    match raw {
        Some("idle") => Status::Idle,
        Some("running") => Status::Working,
        _ => Status::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide_covers_every_branch() {
        const MAX: u32 = 20;
        for (skips, status, actionable, continued, expected) in [
            // Fewer than the limit in a row: always the ordinary backoff.
            (0, Status::Idle, true, 0, Decision::Wait),
            (LIMIT - 1, Status::Idle, true, 0, Decision::Wait),
            (LIMIT - 1, Status::Unknown, true, 0, Decision::Wait),
            // Not ours (disabled, unwatched, or a continuation is pending): never acts.
            (LIMIT, Status::Idle, false, 0, Decision::Wait),
            (LIMIT + 5, Status::Unknown, false, 0, Decision::Wait),
            // Still running: the stall rules own it, no continuation.
            (LIMIT, Status::Working, true, 0, Decision::Wait),
            // Finished and under budget: continue at the limit.
            (LIMIT, Status::Idle, true, 0, Decision::Continue),
            (LIMIT, Status::Idle, true, MAX - 1, Decision::Continue),
            (LIMIT + 7, Status::Idle, true, 3, Decision::Continue),
            // Budget spent: a person decides.
            (LIMIT, Status::Idle, true, MAX, Decision::Ask),
            (LIMIT, Status::Idle, true, MAX + 1, Decision::Ask),
            // State unknown: never send blind, ask once.
            (LIMIT, Status::Unknown, true, 0, Decision::Ask),
            (LIMIT, Status::Done, true, 0, Decision::Ask),
        ] {
            assert_eq!(
                decide(skips, status, actionable, continued, MAX),
                expected,
                "skips={skips} {status:?} actionable={actionable} continued={continued}"
            );
        }
    }

    #[test]
    fn limit_stays_below_the_failure_cap() {
        // The caller caps its skip counter at 10; the limit must be reachable.
        assert!(LIMIT >= 1 && LIMIT < 10);
    }

    #[test]
    fn observed_status_trusts_only_idle_and_running() {
        for (raw, expected) in [
            (Some("idle"), Status::Idle),
            (Some("running"), Status::Working),
            (Some("unknown"), Status::Unknown),
            (Some("done"), Status::Unknown),
            (Some(""), Status::Unknown),
            (None, Status::Unknown),
        ] {
            assert_eq!(observed(raw), expected, "{raw:?}");
        }
    }

    #[test]
    fn skips_add_gate_misses_and_stay_capped() {
        for (unavailable, busy, expected) in [(0, 0, 0), (1, 2, 3), (2, 0, 2), (0, 3, 3), (9, 9, 10), (u32::MAX, u32::MAX, 10)] {
            assert_eq!(skips(unavailable, busy), expected, "{unavailable}+{busy}");
        }
        // A gate starved for LIMIT ticks counts as an unavailable snapshot on its own.
        assert_eq!(decide(skips(0, LIMIT), Status::Idle, true, 0, 20), Decision::Continue);
        assert_eq!(decide(skips(1, LIMIT - 2), Status::Idle, true, 0, 20), Decision::Wait);
    }
}
