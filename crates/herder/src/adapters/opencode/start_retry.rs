//! Pure: whether a native OpenCode owner that failed to start is tried again, and after what
//! pause. A server that could not be reached (down, restarting, overloaded) is tried again
//! with growing pauses; a refused identity or a wrong profile is not, because trying again
//! cannot change the answer.
use super::connection::OpenCodeConnectionError;
use std::time::Duration;

/// The first pause after a failed start.
pub const FIRST_PAUSE: Duration = Duration::from_millis(250);
/// The longest pause between two background tries.
pub const MAX_PAUSE: Duration = Duration::from_secs(60);
/// How long herder's own start waits for one owner before it serves without it.
pub const STARTUP_BUDGET: Duration = Duration::from_secs(2);

/// What one failed start means for the next try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartFailure {
    /// The server did not answer, or answered that it is not ready yet.
    Unreachable,
    /// The server answered no for good: identity, API or profile.
    Refused,
}

/// Pure: the kind of a connection error.
pub fn classify(error: &OpenCodeConnectionError) -> StartFailure {
    match error {
        OpenCodeConnectionError::Transport
        | OpenCodeConnectionError::HttpStatus(502..=504) => StartFailure::Unreachable,
        _ => StartFailure::Refused,
    }
}

/// Pure: the pause before the next try after `failures` failed tries in a row, or None when
/// the owner is not tried again. 250 ms, 500 ms, 1 s, ... at most 60 s.
pub fn next_pause(failure: StartFailure, failures: u32) -> Option<Duration> {
    if failure == StartFailure::Refused || failures == 0 {
        return None;
    }
    let factor = 1u32.checked_shl(failures - 1).unwrap_or(u32::MAX);
    Some(FIRST_PAUSE.saturating_mul(factor).min(MAX_PAUSE))
}


/// Pure: how much of the advertised startup budget remains for the current attempt.
pub fn remaining_budget(elapsed: Duration) -> Duration {
    STARTUP_BUDGET.saturating_sub(elapsed)
}
\n/// Pure: the pause during herder's own start, or None when the owner should come up as
/// unavailable now and be tried again in the background. The start never waits past the budget.
pub fn startup_pause(failure: StartFailure, failures: u32, elapsed: Duration) -> Option<Duration> {
    next_pause(failure, failures).filter(|pause| elapsed.saturating_add(*pause) <= STARTUP_BUDGET)
}

#[cfg(test)]
mod tests {
    use super::*;
    use OpenCodeConnectionError as E;

    #[test]
    fn only_an_unreachable_server_is_tried_again() {
        let cases = [
            (E::Transport, StartFailure::Unreachable),
            (E::HttpStatus(502), StartFailure::Unreachable),
            (E::HttpStatus(503), StartFailure::Unreachable),
            (E::HttpStatus(504), StartFailure::Unreachable),
            (E::HttpStatus(500), StartFailure::Refused),
            (E::HttpStatus(404), StartFailure::Refused),
            (E::Unauthorized, StartFailure::Refused),
            (E::IncompatibleApi, StartFailure::Refused),
            (E::MissingEndpoint, StartFailure::Refused),
            (E::InvalidEndpoint, StartFailure::Refused),
            (E::InvalidDescription, StartFailure::Refused),
        ];
        for (error, want) in cases {
            assert_eq!(classify(&error), want, "{error:?}");
        }
    }

    #[test]
    fn pauses_grow_and_stop_growing() {
        let ms = |n| next_pause(StartFailure::Unreachable, n).map(|d| d.as_millis());
        let cases = [(0, None), (1, Some(250)), (2, Some(500)), (3, Some(1_000)), (5, Some(4_000)),
            (8, Some(32_000)), (9, Some(60_000)), (40, Some(60_000)), (u32::MAX, Some(60_000))];
        for (failures, want) in cases {
            assert_eq!(ms(failures), want, "failures {failures}");
        }
    }

    #[test]
    fn a_refused_start_is_never_tried_again() {
        for failures in [1, 2, 10, 1_000] {
            assert_eq!(next_pause(StartFailure::Refused, failures), None);
            assert_eq!(startup_pause(StartFailure::Refused, failures, Duration::ZERO), None);
        }
    }

    #[test]
    fn remaining_budget_never_exceeds_or_underflows() {
        assert_eq!(remaining_budget(Duration::ZERO), STARTUP_BUDGET);
        assert_eq!(remaining_budget(Duration::from_secs(1)), Duration::from_secs(1));
        assert_eq!(remaining_budget(STARTUP_BUDGET), Duration::ZERO);
        assert_eq!(remaining_budget(STARTUP_BUDGET + Duration::from_secs(1)), Duration::ZERO);
    }

    #[test]
    fn the_start_waits_only_within_its_budget() {
        let u = StartFailure::Unreachable;
        let ms = Duration::from_millis;
        let cases = [
            ("first failure", 1, ms(0), Some(ms(250))),
            ("third failure", 3, ms(750), Some(ms(1_000))),
            ("exactly at the budget", 3, ms(1_000), Some(ms(1_000))),
            ("would pass the budget", 4, ms(1_750), None),
            ("budget spent", 1, ms(2_000), None),
        ];
        for (name, failures, elapsed, want) in cases {
            assert_eq!(startup_pause(u, failures, elapsed), want, "{name}");
        }
    }
}
