//! Pure: how long a failed item waits before it is planned again.
pub const BASE_MS: u64 = 30_000;
pub const MAX_MS: u64 = 300_000;

/// The last failure of one item: how many times in a row it failed, and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub attempts: u32,
    pub at_ms: u64,
    /// Not tried again by time alone: only a changed file clears the record.
    pub held: bool,
}

/// Pure: the wait after `attempts` failures in a row: 30 s, 60 s, 120 s, then at most 300 s.
pub fn delay_ms(attempts: u32) -> u64 {
    match attempts {
        0 => 0,
        n => BASE_MS.checked_shl(n - 1).unwrap_or(MAX_MS).min(MAX_MS),
    }
}

/// Pure: an item with no failure, or whose wait is over, may be planned now.
pub fn due(failure: Option<Failure>, now_ms: u64) -> bool {
    failure.is_none_or(|f| !f.held && now_ms >= f.at_ms.saturating_add(delay_ms(f.attempts)))
}

/// Pure: the failure record after one more failure. The count continues from `previous`.
pub fn after_failure(previous: Option<Failure>, now_ms: u64) -> Failure {
    Failure {
        attempts: previous.map_or(0, |f| f.attempts).saturating_add(1),
        at_ms: now_ms,
        held: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays() {
        let cases = [(0, 0), (1, 30_000), (2, 60_000), (3, 120_000), (4, 240_000), (5, 300_000), (6, 300_000), (40, 300_000)];
        for (attempts, want) in cases {
            assert_eq!(delay_ms(attempts), want, "attempts {attempts}");
        }
    }

    #[test]
    fn due_only_after_the_wait() {
        let f = Failure { attempts: 2, at_ms: 1_000, held: false };
        let cases = [
            ("never failed", None, 0, true),
            ("inside the wait", Some(f), 1_000 + 59_999, false),
            ("wait is over", Some(f), 1_000 + 60_000, true),
            ("held for a changed file", Some(Failure { held: true, ..f }), 10_000_000, false),
            ("long after", Some(f), 10_000_000, true),
        ];
        for (name, failure, now, want) in cases {
            assert_eq!(due(failure, now), want, "{name}");
        }
    }

    #[test]
    fn failures_count_up_and_a_reset_starts_again() {
        let first = after_failure(None, 5);
        assert_eq!(first, Failure { attempts: 1, at_ms: 5, held: false });
        let second = after_failure(Some(first), 40_005);
        assert_eq!(second, Failure { attempts: 2, at_ms: 40_005, held: false });
        // A changed list clears the record, so the next failure waits 30 s again.
        assert_eq!(after_failure(None, 90_000).attempts, 1);
    }
}
