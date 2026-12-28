//! Pure rule for when a session whose page could not be read may be polled again.
//! The watchdog tick is short; this decides how soon one session is looked at once more.
//! A session is never read more than once per `MIN_POLL`, a session with no mounted tab
//! or a failing read backs off exponentially up to a ceiling, and a pause the provider
//! asked for (`retry_after_ms`, rate limit or profile cooldown) is never shortened.
use super::auto_continue::observation_retry_due;

/// The least pause between two reads of the same session.
pub const MIN_POLL: u64 = 60;
/// Ceiling of the backoff for a failing read. Short enough that the fail-open
/// continuation (six misses and three minutes without a snapshot) stays reachable.
pub const READ_CEILING: u64 = 300;
/// A hint longer than this is treated as this long, so a bogus value cannot park a session.
pub const HINT_CEILING: u64 = 3600;
/// The longest backoff for a session with no mounted tab when no interval is configured.
pub const UNMOUNTED_CEILING: u64 = 1800;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    /// The session has no mounted tab: nothing to read until a person opens it.
    Unmounted,
    /// The read itself failed (network, rate limit).
    ReadFailed,
    /// Anything else that left the sample unbound.
    Other,
}

/// When to look at the session again. `failures` counts the misses in a row, this one
/// included. `retry_after_ms` is the pause the failing read asked for, if it said so.
pub fn next_poll(
    miss: Miss,
    enabled: bool,
    now: u64,
    interval: u64,
    failures: u32,
    retry_after_ms: Option<u64>,
) -> u64 {
    let backoff = |ceiling: u64| {
        let steps = failures.saturating_sub(1).min(16);
        MIN_POLL.saturating_mul(1u64 << steps).min(ceiling)
    };
    let pause = match miss {
        Miss::Unmounted => backoff(interval.clamp(MIN_POLL, UNMOUNTED_CEILING)),
        Miss::ReadFailed => backoff(READ_CEILING),
        Miss::Other => observation_retry_due(enabled, 0, interval, failures).max(MIN_POLL),
    };
    let asked = retry_after_ms.map_or(0, |ms| ms.div_ceil(1000).min(HINT_CEILING));
    now.saturating_add(pause.max(asked))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_table() {
        use Miss::*;
        // (miss, enabled, interval, failures, retry_after_ms, expected pause)
        let table: [(Miss, bool, u64, u32, Option<u64>, u64); 18] = [
            // never more often than MIN_POLL, even for the quick first checks
            (Other, true, 1800, 1, None, 60),
            (Other, true, 1800, 2, None, 60),
            (Other, true, 10, 1, None, 60),
            // unmounted tab doubles from MIN_POLL up to the interval
            (Unmounted, true, 1800, 1, None, 60),
            (Unmounted, true, 1800, 2, None, 120),
            (Unmounted, true, 1800, 3, None, 240),
            (Unmounted, true, 1800, 6, None, 1800),
            (Unmounted, true, 1800, 40, None, 1800),
            (Unmounted, true, 300, 6, None, 300),
            // a tiny interval still gets the floor
            (Unmounted, true, 10, 5, None, 60),
            // failed read has the lower ceiling
            (ReadFailed, true, 1800, 1, None, 60),
            (ReadFailed, true, 1800, 3, None, 240),
            (ReadFailed, true, 1800, 4, None, 300),
            (ReadFailed, true, 1800, 10, None, 300),
            // the provider's pause is never shortened, rounded up to seconds
            (ReadFailed, true, 1800, 1, Some(90_500), 91),
            (ReadFailed, true, 1800, 1, Some(5_000), 60),
            // a bogus hint is bounded
            (ReadFailed, true, 1800, 1, Some(10_000_000), 3600),
            // disabled continuation keeps the ordinary exponential of the interval
            (Other, false, 60, 2, None, 240),
        ];
        for (miss, enabled, interval, failures, hint, expected) in table {
            assert_eq!(
                next_poll(miss, enabled, 1000, interval, failures, hint),
                1000 + expected,
                "{miss:?} enabled={enabled} interval={interval} failures={failures} hint={hint:?}"
            );
        }
    }

    #[test]
    fn failure_counter_never_overflows_the_backoff() {
        assert_eq!(next_poll(Miss::Unmounted, true, 0, 1800, u32::MAX, None), 1800);
        assert_eq!(next_poll(Miss::ReadFailed, true, u64::MAX - 5, 1800, 9, None), u64::MAX);
    }

    #[test]
    fn matches_the_old_rule_above_the_floor() {
        // Past the floor the unbound-sample rule is unchanged.
        for failures in 0..12 {
            let old = observation_retry_due(false, 0, 60, failures);
            assert_eq!(next_poll(Miss::Other, false, 0, 60, failures, None), old.max(MIN_POLL));
        }
    }
}
