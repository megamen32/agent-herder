//! A polled child (ChatGPT) whose thread read keeps failing is read less and less often. The scan of a chat parent's children
//! reads every bound chat on every tick, and each read of a chat that is not open is a tab opened by the browser
//! runner (10-18 s when it fails). Dozens of stale children kept the serial runner busy all day and a `session_create`
//! queued behind them timed out. A failure postpones the next read (30 s, doubling to about an hour: a dead chat costs a tab only once an hour); a good read clears it.
use super::{BoundOwner, RegistrationKey, profiles};
use std::{collections::HashMap, sync::{Mutex, OnceLock}};

const BASE_MS: u64 = 30_000;
const MAX_DOUBLINGS: u32 = 7;

/// Pure: the pause after `failures` failed reads in a row (at least one).
pub(super) fn gap_ms(failures: u32) -> u64 {
    BASE_MS << failures.saturating_sub(1).min(MAX_DOUBLINGS)
}

/// Pure: may the child be read now, given `(failures, last failure at)`.
pub(super) fn due(entry: Option<(u32, u64)>, now: u64) -> bool {
    entry.is_none_or(|(failures, at)| now >= at.saturating_add(gap_ms(failures)))
}

/// Pure: the entry after one more read ended `ok` or not.
pub(super) fn after(entry: Option<(u32, u64)>, ok: bool, now: u64) -> Option<(u32, u64)> {
    (!ok).then(|| (entry.map_or(0, |(failures, _)| failures).saturating_add(1), now))
}

/// An owner that has no event feed and no input polling is scanned by thread reads on every tick: those reads back off.
pub(super) fn polled(owner: &BoundOwner) -> bool {
    owner.callback_events.is_none() && !profiles::profile(&owner.harness).callback_inputs
}

fn book() -> &'static Mutex<HashMap<RegistrationKey, (u32, u64)>> {
    static BOOK: OnceLock<Mutex<HashMap<RegistrationKey, (u32, u64)>>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

pub(super) fn is_due(key: &RegistrationKey, now: u64) -> bool {
    book().lock().map_or(true, |book| due(book.get(key).copied(), now))
}

pub(super) fn settle(key: &RegistrationKey, ok: bool, now: u64) {
    let Ok(mut book) = book().lock() else { return };
    match after(book.get(key).copied(), ok, now) {
        Some(entry) => { book.insert(key.clone(), entry); }
        None => { book.remove(key); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_pause_after_failed_reads() {
        for (failures, expected) in [(0, 30_000), (1, 30_000), (2, 60_000), (3, 120_000), (5, 480_000), (6, 960_000), (8, 3_840_000), (9, 3_840_000), (40, 3_840_000)] {
            assert_eq!(gap_ms(failures), expected, "{failures}");
        }
    }

    #[test]
    fn table_a_child_is_due_once_its_pause_is_over() {
        for (entry, now, expected) in [
            (None, 0, true),
            (Some((1, 1_000)), 30_999, false),
            (Some((1, 1_000)), 31_000, true),
            (Some((3, 1_000)), 100_000, false),
            (Some((3, 1_000)), 121_000, true),
            (Some((9, 1_000)), 3_000_000, false),
            (Some((9, 1_000)), 3_841_000, true),
        ] {
            assert_eq!(due(entry, now), expected, "{entry:?} {now}");
        }
    }

    #[test]
    fn failures_pile_up_and_a_good_read_clears_them() {
        let one = after(None, false, 10);
        assert_eq!(one, Some((1, 10)));
        assert_eq!(after(one, false, 50_000), Some((2, 50_000)));
        assert_eq!(after(one, true, 50_000), None);
    }
}
