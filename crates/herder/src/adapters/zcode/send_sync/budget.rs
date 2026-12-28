//! Pure decisions of the synchronous send's one deadline: how much of the budget is left after an
//! elapsed time, and how long the turn wait pauses before its next read. The edge measures the
//! elapsed time and applies the deadline; nothing here reads a clock.
use std::time::Duration;

/// The time left of `budget` after `elapsed`, or `None` once it is spent. A native call may
/// start only while time is left.
pub fn remaining(budget: Duration, elapsed: Duration) -> Option<Duration> {
    budget.checked_sub(elapsed).filter(|left| !left.is_zero())
}

/// The pause before the next read: the poll interval, but never longer than the time left.
pub fn pause(poll: Duration, left: Duration) -> Duration {
    poll.min(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn remaining_is_the_budget_minus_the_elapsed_time_until_it_is_spent() {
        let cases = [
            (ms(15_000), ms(0), Some(ms(15_000))),
            (ms(15_000), ms(14_750), Some(ms(250))),
            (ms(15_000), ms(14_999), Some(ms(1))),
            (ms(15_000), ms(15_000), None),
            (ms(15_000), ms(20_000), None),
            (ms(0), ms(0), None),
        ];
        for (budget, elapsed, expected) in cases {
            assert_eq!(remaining(budget, elapsed), expected, "budget {budget:?} elapsed {elapsed:?}");
        }
    }

    #[test]
    fn the_pause_is_the_poll_interval_capped_by_the_time_left() {
        let cases = [
            (ms(250), ms(1_000), ms(250)),
            (ms(250), ms(100), ms(100)),
            (ms(250), ms(250), ms(250)),
            (ms(250), ms(0), ms(0)),
        ];
        for (poll, left, expected) in cases {
            assert_eq!(pause(poll, left), expected, "poll {poll:?} left {left:?}");
        }
    }
}
