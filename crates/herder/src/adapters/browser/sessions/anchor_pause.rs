//! A read that finds no anchor tab opens one; when that does not work (the page of the new tab does not load) it is not tried
//! again at once: 30 s, then 60 s, then 120 s. Live 24.12: four tries in a row of 32 s each kept the serial runner busy for two
//! minutes and left a tab behind each.
use std::{sync::Mutex, time::Duration};

/// The longest a read waits for the anchor to open.
pub(super) const WAIT: Duration = Duration::from_secs(5);
const BASE_MS: u64 = 30_000;

static LAST: Mutex<(u32, u64)> = Mutex::new((0, 0));

/// Pure: the pause after `failures` failed tries in a row (none: no pause).
pub(super) fn pause_ms(failures: u32) -> u64 {
    if failures == 0 { 0 } else { BASE_MS << (failures - 1).min(2) }
}

/// Pure: how long is left of the pause that began at `at` after `failures` failures.
pub(super) fn left_at(failures: u32, at: u64, now: u64) -> Option<u64> {
    let until = at.saturating_add(pause_ms(failures));
    (failures > 0 && now < until).then_some(until - now)
}

pub(super) fn left(now: u64) -> Option<u64> {
    let (failures, at) = *LAST.lock().unwrap_or_else(|e| e.into_inner());
    left_at(failures, at, now)
}

pub(super) fn settle(ok: bool, now: u64) {
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    *last = if ok { (0, 0) } else { (last.0.saturating_add(1), now) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_pause_after_failed_anchor_opens_grows_to_two_minutes_and_a_success_clears_it() {
        for (failures, ms) in [(0, 0), (1, 30_000), (2, 60_000), (3, 120_000), (4, 120_000), (40, 120_000)] {
            assert_eq!(pause_ms(failures), ms, "{failures}");
        }
        assert_eq!(left_at(1, 1_000, 1_000), Some(30_000));
        assert_eq!(left_at(1, 1_000, 31_000), None);
        assert_eq!(left_at(2, 1_000, 30_000), Some(31_000));
        assert_eq!(left_at(0, 1_000, 1_000), None);
        assert!(WAIT <= Duration::from_secs(5));
    }
}
