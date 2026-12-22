//! How often an unmounted chat may be read through a tab of ours. Each such read is a request to a
//! site that answers our requests with 429 (a cooldown of ten minutes up to 160, longer each time
//! it happens again), and the autopilot sweeps every bound chat every few seconds. So: at most one
//! such read per profile every `GLOBAL_GAP_MS`, and one per chat every `CHAT_GAP_MS`. A read that is
//! not due is refused with the time to wait, which the caller already understands as `RateLimited`.
use std::{collections::HashMap, sync::{Mutex, OnceLock}};

pub(super) const GLOBAL_GAP_MS: u64 = 15_000;
pub(super) const CHAT_GAP_MS: u64 = 60_000;
const TRACKED: usize = 512;
/// A chat whose reads keep failing is asked less and less often: its gap doubles per failure in a row, up to 8 times.
const MAX_DOUBLINGS: u32 = 3;

/// Pure: the gap before the same chat may be read again after `failures` failed reads in a row.
pub(super) fn chat_gap_ms(failures: u32) -> u64 {
    CHAT_GAP_MS << failures.min(MAX_DOUBLINGS)
}

/// Milliseconds to wait before this read may start; 0 when it may start now.
pub(super) fn wait_ms(last_profile: Option<u64>, last_chat: Option<u64>, failures: u32, now: u64) -> u64 {
    let left = |last: Option<u64>, gap: u64| last.map_or(0, |at| (at + gap).saturating_sub(now));
    left(last_profile, GLOBAL_GAP_MS).max(left(last_chat, chat_gap_ms(failures)))
}

#[derive(Default)]
struct Book {
    profile: HashMap<String, u64>,
    chat: HashMap<String, u64>,
    failures: HashMap<String, u32>,
}

fn book_slot() -> &'static Mutex<Book> {
    static BOOK: OnceLock<Mutex<Book>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

/// Ask to read `chat` of `profile` now; on `Ok` the read is booked.
pub(super) fn book(profile: &str, chat: &str, now: u64) -> Result<(), u64> {
    let Ok(mut book) = book_slot().lock() else { return Ok(()) };
    // A chat id is only unique within its profile.
    let chat = &format!("{profile}/{chat}");
    let failures = book.failures.get(chat.as_str()).copied().unwrap_or(0);
    let wait = wait_ms(book.profile.get(profile).copied(), book.chat.get(chat.as_str()).copied(), failures, now);
    if wait > 0 {
        return Err(wait);
    }
    if book.chat.len() >= TRACKED {
        book.chat.retain(|_, at| now.saturating_sub(*at) < chat_gap_ms(MAX_DOUBLINGS));
        let tracked: Vec<String> = book.chat.keys().cloned().collect();
        book.failures.retain(|key, _| tracked.contains(key));
    }
    book.profile.insert(profile.to_owned(), now);
    book.chat.insert(chat.clone(), now);
    Ok(())
}

/// The read just booked ended: a failure lengthens the chat's gap, a success restores it.
pub(super) fn settle(profile: &str, chat: &str, ok: bool) {
    let Ok(mut book) = book_slot().lock() else { return };
    let key = format!("{profile}/{chat}");
    if ok {
        book.failures.remove(&key);
    } else {
        *book.failures.entry(key).or_insert(0) += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_wait_before_an_open_tab_read() {
        for (profile, chat, failures, now, expected) in [
            (None, None, 0, 1_000, 0),
            (Some(1_000), None, 0, 1_000, 15_000),
            (Some(1_000), None, 0, 11_000, 5_000),
            (Some(1_000), None, 0, 16_000, 0),
            (None, Some(1_000), 0, 20_000, 41_000),
            (Some(1_000), Some(1_000), 0, 20_000, 41_000),
            (Some(19_000), Some(1_000), 0, 20_000, 41_000),
            (Some(100_000), Some(1_000), 0, 20_000, 95_000),
            (None, Some(1_000), 1, 20_000, 101_000),
            (None, Some(1_000), 3, 20_000, 461_000),
            (None, Some(1_000), 9, 20_000, 461_000),
        ] {
            assert_eq!(wait_ms(profile, chat, failures, now), expected, "{profile:?} {chat:?} {failures} {now}");
        }
    }

    #[test]
    fn table_a_chat_that_keeps_failing_is_asked_less_and_less_often() {
        for (failures, expected) in [(0, 60_000), (1, 120_000), (2, 240_000), (3, 480_000), (4, 480_000), (50, 480_000)] {
            assert_eq!(chat_gap_ms(failures), expected, "{failures}");
        }
    }

    #[test]
    fn a_failed_read_lengthens_the_chat_gap_and_a_good_one_restores_it() {
        assert_eq!(book("p-fail", "c", 1_000_000), Ok(()));
        settle("p-fail", "c", false);
        assert_eq!(book("p-fail", "c", 1_070_000), Err(50_000), "one failure: two minutes");
        assert_eq!(book("p-fail", "c", 1_120_000), Ok(()));
        settle("p-fail", "c", true);
        assert_eq!(book("p-fail", "c", 1_190_000), Ok(()), "a success: a minute again");
    }

    #[test]
    fn a_booked_read_blocks_the_profile_briefly_and_its_chat_for_a_minute() {
        assert_eq!(book("p-test", "c1", 100_000), Ok(()));
        assert_eq!(book("p-test", "c2", 100_001), Err(14_999));
        assert_eq!(book("p-test", "c2", 115_000), Ok(()));
        assert_eq!(book("p-test", "c1", 130_000), Err(30_000));
        assert_eq!(book("p-test", "c1", 160_000), Ok(()));
        assert_eq!(book("p-other", "c3", 160_001), Ok(()));
    }

    #[test]
    fn the_same_chat_id_in_another_profile_is_another_chat() {
        assert_eq!(book("q-one", "same-chat", 500_000), Ok(()));
        assert_eq!(book("q-two", "same-chat", 500_001), Ok(()), "only the profile gap would apply across profiles, and these are different profiles");
    }
}
