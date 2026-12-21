//! How often an unmounted chat may be read through a tab of ours. Each such read is a request to a
//! site that answers our requests with 429 (a cooldown of ten minutes up to 160, longer each time
//! it happens again), and the autopilot sweeps every bound chat every few seconds. So: at most one
//! such read per profile every `GLOBAL_GAP_MS`, and one per chat every `CHAT_GAP_MS`. A read that is
//! not due is refused with the time to wait, which the caller already understands as `RateLimited`.
use std::{collections::HashMap, sync::{Mutex, OnceLock}};

pub(super) const GLOBAL_GAP_MS: u64 = 15_000;
pub(super) const CHAT_GAP_MS: u64 = 60_000;
const TRACKED: usize = 512;

/// Milliseconds to wait before this read may start; 0 when it may start now.
pub(super) fn wait_ms(last_profile: Option<u64>, last_chat: Option<u64>, now: u64) -> u64 {
    let left = |last: Option<u64>, gap: u64| last.map_or(0, |at| (at + gap).saturating_sub(now));
    left(last_profile, GLOBAL_GAP_MS).max(left(last_chat, CHAT_GAP_MS))
}

#[derive(Default)]
struct Book {
    profile: HashMap<String, u64>,
    chat: HashMap<String, u64>,
}

/// Ask to read `chat` of `profile` now; on `Ok` the read is booked.
pub(super) fn book(profile: &str, chat: &str, now: u64) -> Result<(), u64> {
    static BOOK: OnceLock<Mutex<Book>> = OnceLock::new();
    let Ok(mut book) = BOOK.get_or_init(Default::default).lock() else { return Ok(()) };
    // A chat id is only unique within its profile.
    let chat = &format!("{profile}/{chat}");
    let wait = wait_ms(book.profile.get(profile).copied(), book.chat.get(chat.as_str()).copied(), now);
    if wait > 0 {
        return Err(wait);
    }
    if book.chat.len() >= TRACKED {
        book.chat.retain(|_, at| now.saturating_sub(*at) < CHAT_GAP_MS);
    }
    book.profile.insert(profile.to_owned(), now);
    book.chat.insert(chat.clone(), now);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_wait_before_an_open_tab_read() {
        for (profile, chat, now, expected) in [
            (None, None, 1_000, 0),
            (Some(1_000), None, 1_000, 15_000),
            (Some(1_000), None, 11_000, 5_000),
            (Some(1_000), None, 16_000, 0),
            (None, Some(1_000), 20_000, 41_000),
            (Some(1_000), Some(1_000), 20_000, 41_000),
            (Some(19_000), Some(1_000), 20_000, 41_000),
            (Some(100_000), Some(1_000), 20_000, 95_000),
        ] {
            assert_eq!(wait_ms(profile, chat, now), expected, "{profile:?} {chat:?} {now}");
        }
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
