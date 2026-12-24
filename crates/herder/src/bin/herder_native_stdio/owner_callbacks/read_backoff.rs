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

/// What one read of a polled child showed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Read {
    /// The read failed.
    Failed,
    /// A turn is running, or a finished turn is not recorded yet: look again soon.
    Active,
    /// Every finished turn it shows is recorded already: nothing waits for this chat.
    Settled,
}

/// The pause of a settled chat is the pause of this many failures in a row (480 s... see `gap_ms`): a chat nobody waits for
/// costs a read, and so a tab of the runner, about every sixteen minutes instead of every pass (live 24.12: 630 children, 25
/// reads per two seconds kept the serial runner busy and opened a tab for each).
pub(super) const SETTLED_FAILURES: u32 = 6;

/// Pure: whether a polled child's reads show it settled: it has finished turns and each one is recorded.
pub(super) fn read_kind(ok: bool, turns_recorded: &[bool]) -> Read {
    match (ok, turns_recorded.is_empty() || turns_recorded.iter().any(|recorded| !recorded)) {
        (false, _) => Read::Failed,
        (true, true) => Read::Active,
        (true, false) => Read::Settled,
    }
}

/// Pure: the entry after one more read.
pub(super) fn after_read(entry: Option<(u32, u64)>, read: Read, now: u64) -> Option<(u32, u64)> {
    match read {
        Read::Failed => after(entry, false, now),
        Read::Active => None,
        Read::Settled => Some((SETTLED_FAILURES, now)),
    }
}

/// An owner that has no event feed and no input polling is scanned by thread reads on every tick: those reads back off.
pub(super) fn polled(owner: &BoundOwner) -> bool {
    owner.callback_events.is_none() && !profiles::profile(&owner.harness).callback_inputs
}

/// How many polled children one scan pass may read. A restart forgets the back-offs, and the first passes then read
/// every child at once (378 thread reads, 17–39 s in one pass at the rollout of 22.12), holding the authority writer
/// while the process is not even ready. Children take turns instead: the window moves on by the budget each pass.
pub(super) const PASS_BUDGET: usize = 25;

/// Pure: whether a pass that has read `reads_done` threads may read one more, whatever the owner (a Full pass used to
/// read every changed child of the controlled owners besides its window of polled ones: 94 reads, 22 s, live 22.12).
/// Children left out stay changed and are taken by the next passes.
pub(super) fn pass_has_room(reads_done: usize) -> bool {
    reads_done < PASS_BUDGET
}

/// Pure: whether child number `index` of `total` is in the window of `budget` children that starts at `start`.
pub(super) fn in_turn(index: usize, total: usize, start: usize, budget: usize) -> bool {
    total == 0 || (index + total - start % total) % total < budget
}

/// Pure: where the window of the next pass starts.
pub(super) fn next_start(start: usize, total: usize, budget: usize) -> usize {
    if total == 0 { 0 } else { (start % total + budget) % total }
}

/// The start of this pass's window; the window of the next pass is moved on.
pub(super) fn begin_pass(total: usize) -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static START: AtomicUsize = AtomicUsize::new(0);
    let start = START.load(Ordering::Relaxed);
    START.store(next_start(start, total, PASS_BUDGET), Ordering::Relaxed);
    if total == 0 { 0 } else { start % total }
}

fn book() -> &'static Mutex<HashMap<RegistrationKey, (u32, u64)>> {
    static BOOK: OnceLock<Mutex<HashMap<RegistrationKey, (u32, u64)>>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

pub(super) fn is_due(key: &RegistrationKey, now: u64) -> bool {
    book().lock().map_or(true, |book| due(book.get(key).copied(), now))
}

pub(super) fn settle(key: &RegistrationKey, read: Read, now: u64) {
    let Ok(mut book) = book().lock() else { return };
    match after_read(book.get(key).copied(), read, now) {
        Some(entry) => { book.insert(key.clone(), entry); }
        None => { book.remove(key); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_a_settled_chat_is_read_about_every_sixteen_minutes_and_an_active_one_at_once() {
        assert_eq!(read_kind(false, &[true]), Read::Failed);
        assert_eq!(read_kind(true, &[]), Read::Active, "a running turn shows no finished turn");
        assert_eq!(read_kind(true, &[true, false]), Read::Active, "a finished turn that is not recorded yet");
        assert_eq!(read_kind(true, &[true]), Read::Settled);
        let settled = after_read(None, Read::Settled, 1_000);
        assert_eq!(settled, Some((SETTLED_FAILURES, 1_000)));
        assert!(!due(settled, 1_000 + 959_999) && due(settled, 1_000 + 960_000));
        assert_eq!(after_read(settled, Read::Active, 2_000), None, "a chat that moves again is read at once");
        assert_eq!(after_read(settled, Read::Failed, 5_000), Some((SETTLED_FAILURES + 1, 5_000)));
        assert_eq!(after_read(None, Read::Failed, 5_000), Some((1, 5_000)));
    }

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
    fn table_a_pass_reads_a_window_of_children_and_every_child_gets_its_turn() {
        // 594 children, 25 per pass: 24 passes cover all of them, each exactly once.
        let (total, budget) = (594, 25);
        let mut start = 0;
        let mut turns = vec![0u32; total];
        let mut passes = 0;
        loop {
            let mut taken = 0;
            for index in 0..total {
                if in_turn(index, total, start, budget) {
                    turns[index] += 1;
                    taken += 1;
                }
            }
            assert!(taken <= budget, "{taken}");
            passes += 1;
            start = next_start(start, total, budget);
            if start < budget { break; }
        }
        assert!((23..=25).contains(&passes), "{passes}");
        assert!(turns.iter().all(|t| (1..=2).contains(t)), "{turns:?}");
        // The window wraps around the end, and a small store is read whole.
        assert!(in_turn(1, 10, 8, 4) && in_turn(9, 10, 8, 4) && !in_turn(2, 10, 8, 4));
        assert!((0..10).all(|i| in_turn(i, 10, 3, 25)));
        assert!(in_turn(0, 0, 0, 25) && next_start(7, 0, 25) == 0);
    }

    #[test]
    fn table_one_pass_reads_at_most_the_budget_of_threads_in_all() {
        for (done, expected) in [(0, true), (24, true), (25, false), (94, false)] {
            assert_eq!(pass_has_room(done), expected, "{done}");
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
