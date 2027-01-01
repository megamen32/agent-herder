//! The end of a child's turn is read when its harness says so, not by the next
//! full pass. Live 29.12: OpenCode said "the turn ended" at once, the read that
//! followed still saw the turn running (the store lags the event by a moment),
//! and nothing looked again until the five-minute pass: callbacks came after
//! 98-1106 s. Now a child named by an event is read whatever its pause, and a
//! read that still sees the turn open looks again on the next ticks, a few times.
//! The full pass stays as the safety net.

/// Follow-up reads after an event whose read still saw the turn open.
pub(super) const FOLLOW_UPS: u8 = 5;
pub(super) const FOLLOW_UP_INTERVAL_MS: u64 = 2_000;

/// Pure: a follow-up is due only after the interval since the previous read.
pub(super) fn follow_due(not_before: Option<u64>, at: u64) -> bool {
    not_before.is_none_or(|not_before| at >= not_before)
}

/// Pure: may the child be read in this pass? A pending end-of-turn event is
/// paced independently of the ordinary pause/age schedule.
pub(super) fn due_now(due: bool, event: bool, event_due: bool) -> bool {
    if event { event_due } else { due }
}

pub(super) fn next_follow_at(at: u64) -> u64 {
    at.saturating_add(FOLLOW_UP_INTERVAL_MS)
}

/// Pure: the follow-up count after one read, or `None` when nothing follows.
/// `event`: the read was made for an event or a follow-up; `open`: it still saw
/// the newest turn open; `attempts`: follow-ups already made.
pub(super) fn follow_after(event: bool, open: bool, attempts: u8) -> Option<u8> {
    (event && open && attempts < FOLLOW_UPS).then_some(attempts.saturating_add(1))
}

/// Pure: does a read of this owner's child book a pause (a settled child is
/// read again after sixteen minutes, or at once on an event or a send)?
/// Before, only owners without events booked, so the full pass re-read every
/// settled OpenCode child every five minutes.
pub(super) fn books_reads(polled: bool, event_feed: bool, controlled: bool) -> bool {
    polled || (event_feed && !controlled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_an_event_makes_the_child_due_only_when_its_follow_up_is_due() {
        for (due, event, event_due, expected) in [
            (false, false, false, false),
            (true, false, false, true),
            (false, true, false, false),
            (true, true, false, false),
            (false, true, true, true),
            (true, true, true, true),
        ] {
            assert_eq!(due_now(due, event, event_due), expected, "due={due} event={event} event_due={event_due}");
        }
    }

    #[test]
    fn follow_up_interval_is_measured_from_the_previous_observation() {
        let next = next_follow_at(100);
        assert_eq!(next, 100 + FOLLOW_UP_INTERVAL_MS);
        assert!(!follow_due(Some(next), next - 1));
        assert!(follow_due(Some(next), next));
        assert!(follow_due(None, 100));
    }

    #[test]
    fn table_a_read_that_still_sees_the_turn_open_looks_again_a_few_times() {
        for (event, open, attempts, expected) in [
            (true, true, 0, Some(1)),
            (true, true, FOLLOW_UPS - 1, Some(FOLLOW_UPS)),
            (true, true, FOLLOW_UPS, None),
            (true, false, 0, None),
            (false, true, 0, None),
            (false, false, 3, None),
        ] {
            assert_eq!(follow_after(event, open, attempts), expected, "event={event} open={open} attempts={attempts}");
        }
    }

    #[test]
    fn table_which_owners_book_a_pause_after_a_read() {
        for (polled, event_feed, controlled, expected) in [
            (true, false, false, true),
            (false, true, false, true),
            (false, true, true, false),
            (false, false, true, false),
            (false, false, false, false),
        ] {
            assert_eq!(books_reads(polled, event_feed, controlled), expected, "polled={polled} events={event_feed} controlled={controlled}");
        }
    }

    /// Reads of one hour, as the passes make them: `children` settled children,
    /// a full pass every five minutes, and an end-of-turn event for one child
    /// every `event_every` ms (its turn ends, its read sees it ended).
    fn reads_in_an_hour(children: usize, event_every: u64, booked: bool) -> usize {
        use super::super::read_backoff::{Read, after_read, due_or_sent};
        let mut book: Vec<Option<(u32, u64)>> = vec![None; children];
        let mut reads = 0;
        for second in (0..3_600u64).step_by(2) {
            let now = second * 1_000;
            let full = second % 300 == 0;
            let event = (now % event_every == 0).then_some((now / event_every) as usize % children);
            for (index, entry) in book.iter_mut().enumerate() {
                let named = event == Some(index);
                if !(full || named) || !due_now(due_or_sent(*entry, now, || None), named, named) {
                    continue;
                }
                reads += 1;
                if booked { *entry = after_read(*entry, Read::Settled, now); }
            }
        }
        reads
    }

    #[test]
    fn reads_per_hour_are_not_higher_than_before() {
        // Live 29.12: 51 children were read one by one in each five-minute pass.
        let before = 51 * 12;
        let after = reads_in_an_hour(51, 120_000, books_reads(false, true, false));
        assert!(after <= before, "before {before} reads an hour, after {after}");
        assert!(after >= 30, "every one of the 30 events in the hour is read: {after}");
    }
}
