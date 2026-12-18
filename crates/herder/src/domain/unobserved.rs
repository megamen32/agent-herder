//! Pure decision for a stall check whose page snapshot stays unavailable.
//! Without a snapshot the watchdog cannot read the answer. Project policy is to
//! warn and go on, not to ask a person: after a long enough run of checks without
//! one it sends a single continuation with a warning, and asks only once the
//! continuation budget is spent. Callers keep the budget and the debounce fences.
use super::stall_watchdog::Status;

/// Checks in a row without a usable snapshot before the watchdog stops waiting for one.
pub const LIMIT: u32 = 6;

/// Continuations the watchdog may send without ever reading the page. Without a snapshot it
/// cannot tell that the work is done, so a finished chat would otherwise get the whole
/// continuation budget, one «продолжай» every few minutes, before anyone is asked.
pub const BLIND_MAX: u32 = 3;

/// The continuation limit that applies while the page cannot be read.
pub fn blind_budget(max: u32) -> u32 {
    max.min(BLIND_MAX)
}

/// How long a run of checks must have gone without a snapshot before the watchdog acts.
/// A turn of the adapters we watch lasts seconds to a couple of minutes; acting sooner
/// would hit a turn that is still going.
pub const MIN_BLIND_SECS: u64 = 180;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Look again on the ordinary backoff.
    Wait,
    /// Send the next step, with a warning in the log.
    Continue,
    /// A person decides, once: the continuation budget is spent.
    Ask,
}

/// `skips` counts the checks in a row without a usable snapshot, this one included.
/// `status` is the activity the browser still reported. `actionable` says the
/// session is ours to continue: enabled, watched since its input, nothing pending.
/// `blind_secs` is how long the run of checks without a snapshot has lasted.
/// `continued` counts the continuations already sent, `max` is the limit.
pub fn decide(skips: u32, status: Status, actionable: bool, blind_secs: u64, continued: u32, max: u32) -> Decision {
    use Decision::*;
    if skips < LIMIT || blind_secs < MIN_BLIND_SECS || !actionable {
        return Wait;
    }
    match status {
        Status::Working => Wait,
        Status::Idle | Status::Done | Status::Unknown if continued < max => Continue,
        Status::Idle | Status::Done | Status::Unknown => Ask,
    }
}

/// Seconds since a run of blind checks began; `since` is 0 when none has begun.
pub fn blind_secs(since: u64, now: u64) -> u64 {
    if since == 0 { 0 } else { now.saturating_sub(since) }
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
        const LATE: u64 = MIN_BLIND_SECS;
        for (skips, status, actionable, blind, continued, expected) in [
            // Too few checks in a row, or too soon after the run began: wait.
            (0, Status::Idle, true, LATE, 0, Decision::Wait),
            (LIMIT - 1, Status::Unknown, true, LATE, 0, Decision::Wait),
            (LIMIT, Status::Unknown, true, LATE - 1, 0, Decision::Wait),
            (LIMIT, Status::Unknown, true, 0, 0, Decision::Wait),
            // Not ours (disabled, unwatched, or a continuation is pending): never acts.
            (LIMIT, Status::Idle, false, LATE, 0, Decision::Wait),
            (LIMIT + 4, Status::Unknown, false, LATE * 9, 0, Decision::Wait),
            // Still running: the stall rules own it, no continuation.
            (LIMIT, Status::Working, true, LATE, 0, Decision::Wait),
            // Long enough blind, whatever the state: continue with a warning, not ask.
            (LIMIT, Status::Idle, true, LATE, 0, Decision::Continue),
            (LIMIT, Status::Unknown, true, LATE, 0, Decision::Continue),
            (LIMIT + 3, Status::Done, true, LATE * 2, MAX - 1, Decision::Continue),
            // Budget spent: only then a person decides.
            (LIMIT, Status::Idle, true, LATE, MAX, Decision::Ask),
            (LIMIT, Status::Unknown, true, LATE, MAX + 1, Decision::Ask),
        ] {
            assert_eq!(
                decide(skips, status, actionable, blind, continued, MAX),
                expected,
                "skips={skips} {status:?} actionable={actionable} blind={blind} continued={continued}"
            );
        }
    }

    #[test]
    fn a_blind_session_gets_a_small_share_of_the_budget() {
        for (max, expected) in [(0, 0), (1, 1), (3, 3), (4, 3), (20, 3), (u32::MAX, 3)] {
            assert_eq!(blind_budget(max), expected, "{max}");
        }
        // Past it a person is asked, not another continuation sent.
        assert_eq!(decide(LIMIT, Status::Idle, true, MIN_BLIND_SECS, BLIND_MAX, blind_budget(20)), Decision::Ask);
        assert_eq!(decide(LIMIT, Status::Idle, true, MIN_BLIND_SECS, BLIND_MAX - 1, blind_budget(20)), Decision::Continue);
    }

    #[test]
    fn blind_run_length_is_measured_from_its_first_check() {
        for (since, now, expected) in [(0, 500, 0), (100, 100, 0), (100, 280, 180), (500, 100, 0)] {
            assert_eq!(blind_secs(since, now), expected, "{since}->{now}");
        }
    }

    #[test]
    fn limit_stays_below_the_failure_cap() {
        // The caller caps its skip counter at 10; the limit must be reachable.
        assert!(LIMIT >= 1 && LIMIT < CAP);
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
        assert_eq!(decide(skips(0, LIMIT), Status::Idle, true, MIN_BLIND_SECS, 0, 20), Decision::Continue);
        assert_eq!(decide(skips(1, LIMIT - 2), Status::Idle, true, MIN_BLIND_SECS, 0, 20), Decision::Wait);
    }
}
