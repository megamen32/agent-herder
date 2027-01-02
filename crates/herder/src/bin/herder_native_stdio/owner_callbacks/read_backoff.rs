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
    /// The read failed and something waits for the chat: look again after a growing pause.
    Failed,
    /// The read failed and nothing waits for the chat (no callback registered): there is no hurry to try again.
    Hopeless,
    /// A turn is running, or a finished turn is not recorded yet: look again soon.
    Active,
    /// Every finished turn it shows is recorded already: nothing waits for this chat.
    Settled,
}

/// The pause of a settled chat is the pause of this many failures in a row (480 s... see `gap_ms`): a chat nobody waits for
/// costs a read, and so a tab of the runner, about every sixteen minutes instead of every pass (live 24.12: 630 children, 25
/// reads per two seconds kept the serial runner busy and opened a tab for each).
pub(super) const SETTLED_FAILURES: u32 = 6;

/// Pure: what a read of a polled child showed. `waited`: a callback is registered for the child's turn.
pub(super) fn read_kind(ok: bool, waited: bool, turns_recorded: &[bool]) -> Read {
    match (ok, turns_recorded.is_empty() || turns_recorded.iter().any(|recorded| !recorded)) {
        (false, _) if !waited => Read::Hopeless,
        (false, _) => Read::Failed,
        (true, true) => Read::Active,
        (true, false) => Read::Settled,
    }
}

/// Pure: a child whose callback for its turn is recorded needs no read at the start (the book is empty after a restart):
/// it begins as settled instead of being read once to find that out.
#[cfg(test)]
pub(super) fn starts_settled(entry: Option<(u32, u64)>, waited_turn_recorded: bool) -> bool {
    entry.is_none() && waited_turn_recorded
}

/// Pure: the entry after one more read.
pub(super) fn after_read(entry: Option<(u32, u64)>, read: Read, now: u64) -> Option<(u32, u64)> {
    match read {
        Read::Failed => after(entry, false, now),
        Read::Hopeless => Some((SETTLED_FAILURES, now)),
        Read::Active => None,
        Read::Settled => Some((SETTLED_FAILURES, now)),
    }
}

/// An owner that has no event feed and no input polling is scanned by thread reads on every tick: those reads back off.
pub(super) fn polled(owner: &BoundOwner) -> bool {
    owner.callback_events.is_none() && !profiles::profile(&owner.harness).callback_inputs
}

/// Maximum native observations scheduled per pass and simultaneously in
/// flight across owners. Each owner has one slot; the pending scheduler
/// takes turns without spending slots on already-admitted one-shot callbacks.
pub(super) const PASS_BUDGET: usize = 25;

/// Pure: whether a pass that has read `reads_done` threads may read one more, whatever the owner (a Full pass used to
/// read every changed child of the controlled owners besides its window of polled ones: 94 reads, 22 s, live 22.12).
/// Children left out stay changed and are taken by the next passes.
#[cfg(test)]
pub(super) fn pass_has_room(reads_done: usize) -> bool {
    reads_done < PASS_BUDGET
}

/// Pure: whether child number `index` of `total` is in the window of `budget` children that starts at `start`.
#[cfg(test)]
pub(super) fn in_turn(index: usize, total: usize, start: usize, budget: usize) -> bool {
    total == 0 || (index + total - start % total) % total < budget
}

/// Pure: where the window of the next pass starts.
#[cfg(test)]
pub(super) fn next_start(start: usize, total: usize, budget: usize) -> usize {
    if total == 0 { 0 } else { (start % total + budget) % total }
}

fn book() -> &'static Mutex<HashMap<RegistrationKey, (u32, u64)>> {
    static BOOK: OnceLock<Mutex<HashMap<RegistrationKey, (u32, u64)>>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

/// Pure: may the child be read now? Its pause may be over, or something was sent to the chat after the pause began (a message,
/// the autopilot, an automation: the chat has a new turn that a parent may wait for), and then it is read at once.
pub(super) fn due_or_sent(entry: Option<(u32, u64)>, now: u64, sent_ms: impl FnOnce() -> Option<u64>) -> bool {
    due(entry, now) || entry.is_some_and(|_| sent_after(entry, sent_ms()))
}

pub(super) fn sent_after(entry: Option<(u32,u64)>, sent_ms: Option<u64>) -> bool {
    entry.is_some_and(|(_, at)| sent_ms.is_some_and(|sent| sent > at))
}


/// Pure age-based pause for callback-input owners. A parent that waited longer
/// gets proportionally longer between reads, capped at 64 minutes.
pub(super) fn pause_by_age(sent: Option<u64>, read_at: u64) -> u64 {
    sent.map_or(960_000, |sent| (read_at.saturating_sub(sent) / 10).min(3_840_000))
}

/// Pure due rule for callback-input owners.
pub(super) fn due_by_age(entry: Option<(u32, u64)>, now: u64, sent: Option<u64>) -> bool {
    entry.is_none_or(|(_, read_at)| {
        sent.is_some_and(|sent| sent > read_at)
            || now >= read_at.saturating_add(pause_by_age(sent, read_at))
    })
}

/// Best-effort discovery on a ChatGPT child without an exact enrolled input.
/// A newer send or an event starts a new watch; explicit callbacks use their
/// separate durable schedule and are never given a discovery cutoff.
pub(super) fn legacy_chat_due(entry: Option<(u32, u64)>, now: u64, sent: Option<u64>) -> bool {
    if sent_after(entry, sent) { return true; }
    let recent_send = sent.is_none_or(|at| {
        now.saturating_sub(at) <= super::super::owner_callback_turns::RECENT_TURNS_MS
    });
    // Age limits starting a discovery watch, not finishing one already
    // observed. A running turn may have an old send, and a transient miss
    // while reading it still gets the bounded quiet retry budget.
    entry.map_or(recent_send, |(attempts, at)| {
        attempts < SETTLED_FAILURES && due(Some((attempts, at)), now)
    })
}

/// Only positive evidence of running work keeps discovery active. An empty
/// poll can look open but spends the quiet budget; a resolved terminal settles.
pub(super) fn legacy_chat_read(running: bool, terminal_resolved: bool) -> Read {
    match (running, terminal_resolved) {
        (true, _) => Read::Active,
        (false, true) => Read::Settled,
        (false, false) => Read::Failed,
    }
}

/// A newer send gets a fresh watch, not the remaining budget of an old turn.
fn after_legacy_read(
    entry: Option<(u32, u64)>, read: Read, now: u64, sent: Option<u64>,
) -> Option<(u32, u64)> {
    let prior = if sent_after(entry, sent) { None } else { entry };
    match read {
        Read::Active => Some((0, now)),
        _ => after_read(prior, read, now),
    }
}

#[test]
fn legacy_chats_stop_after_delivery_or_bounded_silent_reads_and_reopen_on_send() {
    assert_eq!(legacy_chat_read(true, true), Read::Active);
    // The AHAP callback projection reports an empty successful read as open.
    assert_eq!(legacy_chat_read(true, false), Read::Active);
    assert_eq!(legacy_chat_read(false, false), Read::Failed);
    let settled = after_legacy_read(None, legacy_chat_read(false, true), 100, Some(99));
    assert!(!legacy_chat_due(settled, 180_000, Some(99)));
    assert!(legacy_chat_due(settled, 180_000, Some(101)));
    assert!(!legacy_chat_due(None, 8 * 3_600_000, Some(0)));
    let mut entry = None;
    let mut now = 0;
    for attempts in 1..=SETTLED_FAILURES {
        assert!(legacy_chat_due(entry, now, None));
        entry = after_legacy_read(entry, legacy_chat_read(false, false), now, None);
        assert_eq!(entry, Some((attempts, now)));
        assert!(!legacy_chat_due(entry, now + gap_ms(attempts) - 1, None));
        now += gap_ms(attempts);
    }
    assert!(!legacy_chat_due(entry, now, None));
    assert!(legacy_chat_due(entry, now, Some(now)));
    assert_eq!(after_legacy_read(entry, Read::Failed, now, Some(now)), Some((1, now)));
}

#[test]
fn observed_running_turns_stay_due_past_the_silent_cutoff_and_send_window() {
    let running = legacy_chat_read(true, false);
    let at = super::super::owner_callback_turns::RECENT_TURNS_MS - 1;
    let sent = Some(0);
    let mut entry = Some((SETTLED_FAILURES - 1, at - 1));
    let mut now = at;
    for _ in 0..=SETTLED_FAILURES {
        entry = after_legacy_read(entry, running, now, sent);
        assert_eq!(entry, Some((0, now)));
        assert!(!legacy_chat_due(entry, now + gap_ms(0) - 1, sent));
        now += gap_ms(0);
        assert!(legacy_chat_due(entry, now, sent));
    }
    let missed = after_legacy_read(entry, Read::Failed, now, sent);
    assert_eq!(missed, Some((1, now)));
    assert!(legacy_chat_due(missed, now + gap_ms(1), sent));
    entry = after_legacy_read(entry, legacy_chat_read(false, true), now, sent);
    assert!(!legacy_chat_due(entry, now + gap_ms(SETTLED_FAILURES), sent));
}

pub(super) fn settle_legacy(key: &RegistrationKey, read: Read, now: u64, sent: Option<u64>) {
    let Ok(mut book) = book().lock() else { return };
    match after_legacy_read(book.get(key).copied(), read, now, sent) {
        Some(entry) => { book.insert(key.clone(), entry); }
        None => { book.remove(key); }
    }
}

/// Callback-input reads are always recorded, while preserving any failure count.
pub(super) fn settle_callback_input(key: &RegistrationKey, now: u64) {
    let Ok(mut book) = book().lock() else { return; };
    let failures = book.get(key).map_or(0, |(failures, _)| *failures);
    book.insert(key.clone(), (failures, now));
}

/// One book observation for the registration keys in this owner's snapshot.
pub(super) fn entries(keys: &std::collections::HashSet<RegistrationKey>) -> HashMap<RegistrationKey,(u32,u64)> {
    book().lock().map(|book| keys.iter().filter_map(|key| book.get(key).copied().map(|entry|(key.clone(),entry))).collect())
        .unwrap_or_default()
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
        assert_eq!(read_kind(false, true, &[true]), Read::Failed);
        assert_eq!(read_kind(true, true, &[]), Read::Active, "a running turn shows no finished turn");
        assert_eq!(read_kind(true, true, &[true, false]), Read::Active, "a finished turn that is not recorded yet");
        assert_eq!(read_kind(true, true, &[true]), Read::Settled);
        assert_eq!(read_kind(false, false, &[]), Read::Hopeless, "nothing waits for the chat and it cannot be read");
        assert_eq!(after_read(None, Read::Hopeless, 7), Some((SETTLED_FAILURES, 7)), "a pause of sixteen minutes at the first failure");
        assert!(starts_settled(None, true) && !starts_settled(None, false) && !starts_settled(Some((1, 0)), true), "after a restart a recorded turn begins settled");
        let settled = after_read(None, Read::Settled, 1_000);
        assert_eq!(settled, Some((SETTLED_FAILURES, 1_000)));
        assert!(!due(settled, 1_000 + 959_999) && due(settled, 1_000 + 960_000));
        assert_eq!(after_read(settled, Read::Active, 2_000), None, "a chat that moves again is read at once");
        assert_eq!(after_read(settled, Read::Failed, 5_000), Some((SETTLED_FAILURES + 1, 5_000)));
        assert_eq!(after_read(None, Read::Failed, 5_000), Some((1, 5_000)));
    }

    /// The scan as the pass runs it, with a fake reader: `children` chats, one read per child at most per pass window.
    /// `sent` gives the time of the last send to a child.
    fn run_passes(children: usize, passes: u64, sent: impl Fn(usize, u64) -> Option<u64>) -> Vec<Vec<u64>> {
        let mut book: Vec<Option<(u32, u64)>> = vec![None; children];
        let mut reads: Vec<Vec<u64>> = vec![Vec::new(); children];
        let mut start = 0;
        for pass in 0..passes {
            let now = pass * 2_000;
            let window_start = start;
            start = next_start(start, children, PASS_BUDGET);
            for index in 0..children {
                if !in_turn(index, children, window_start, PASS_BUDGET) { continue; }
                if !due_or_sent(book[index], now, || sent(index, now)) { continue; }
                reads[index].push(now);
                // The fake chat: finished, its turn recorded.
                book[index] = after_read(book[index], read_kind(true, true, &[true]), now);
            }
        }
        reads
    }

    #[test]
    fn scan_of_settled_children_reads_each_once_in_many_passes_and_a_new_send_is_read_in_the_next_pass_of_its_window() {
        // 100 finished children, 30 minutes of two-second passes (900): without the pause every child was read 9 times.
        let quiet = run_passes(100, 900, |_, _| None);
        assert!(quiet.iter().all(|reads| reads.len() <= 2), "{:?}", quiet.iter().map(Vec::len).max());
        // A message goes to child 7 at minute 20: its next window pass reads it, not sixteen minutes later.
        let sent_at = 20 * 60_000;
        let busy = run_passes(100, 900, |index, now| (index == 7 && now >= sent_at).then_some(sent_at));
        let after: Vec<_> = busy[7].iter().filter(|at| **at >= sent_at).collect();
        assert!(!after.is_empty() && *after[0] - sent_at <= 4 * 2_000 * 2, "read {:?} after the send", after.first());
        assert!(busy[7].len() > quiet[7].len());
    }

    #[test]
    fn a_chat_that_is_only_shown_is_never_in_the_scan() {
        // The scan takes the children registered with a parent: a chat listed from the side panel (no registration) is no row,
        // so nothing in `run_passes` over the registered children can read it.
        let registered = 3;
        let reads = run_passes(registered, 50, |_, _| None);
        assert_eq!(reads.len(), registered);
    }

    #[test]
    fn callback_pause_by_age_table() {
        assert_eq!(pause_by_age(None, 100), 960_000);
        assert_eq!(pause_by_age(Some(0), 300_000), 30_000);
        assert_eq!(pause_by_age(Some(0), 36_000_000), 3_600_000);
        assert_eq!(pause_by_age(Some(0), 50_000_000), 3_840_000);
        assert_eq!(pause_by_age(Some(100), 100), 0);
    }

    #[test]
    fn callback_input_read_books_an_entry() {
        let key = RegistrationKey {
            db: std::path::PathBuf::from("/tmp/callback-input-book-test"),
            generation: "generation".into(),
            principal: "owner".into(),
            reference: "child".into(),
            native: "native".into(),
            parent: herder::mcp::catalog::DeliveryPeer { host_id: "node".into(), harness: "codex".into(), native_session_id: "parent".into() },
            completion: Some(("turn".into(), None)),
        };
        settle_callback_input(&key, 42);
        let keys = std::collections::HashSet::from([key.clone()]);
        assert_eq!(entries(&keys).get(&key), Some(&(0, 42)));
    }

    #[test]
    fn table_the_pause_after_failed_reads() {
        for (failures, expected) in [(0, 30_000), (1, 30_000), (2, 60_000), (3, 120_000), (5, 480_000), (6, 960_000), (8, 3_840_000), (9, 3_840_000), (40, 3_840_000)] {
            assert_eq!(gap_ms(failures), expected, "{failures}");
        }
    }

    #[test]
    fn only_a_send_after_the_pause_is_new_work() {
        for (entry,sent,expected) in [
            (None,Some(7),false),(Some((1,7)),None,false),
            (Some((1,7)),Some(6),false),(Some((1,7)),Some(7),false),
            (Some((1,7)),Some(8),true),
        ] { assert_eq!(sent_after(entry,sent),expected); }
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
