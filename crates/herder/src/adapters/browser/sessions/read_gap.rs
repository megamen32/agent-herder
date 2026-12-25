//! How often an unmounted chat may be read through a tab of ours. Each such read is a request to a
//! site that answers our requests with 429 (a cooldown of ten minutes up to 160, longer each time
//! it happens again), and the autopilot sweeps every bound chat every few seconds. So: at most one
//! such read per profile every `GLOBAL_GAP_MS`, and one per chat every `CHAT_GAP_MS`. A read that is
//! not due is refused with the time to wait, which the caller already understands as `RateLimited`.
//!
//! The callback scan asks for dozens of chats and took nearly every slot of a profile, so a chat somebody asked for was not
//! read for a quarter of an hour (live 25.12). The two kinds of askers therefore take turns: a slot that follows a read of
//! one kind is left to the other kind while that one is waiting.
use std::{collections::HashMap, future::Future, sync::{Mutex, OnceLock}};

pub(super) const GLOBAL_GAP_MS: u64 = 15_000;
pub(super) const CHAT_GAP_MS: u64 = 60_000;
const TRACKED: usize = 512;
/// A chat whose reads keep failing is asked less and less often: its gap doubles per failure in a row, up to 8 times.
const MAX_DOUBLINGS: u32 = 3;

/// How long a refused asker counts as waiting: long enough to come back after the gap it was told.
const WAITING_MS: u64 = 30_000;

/// Who wants the read: herder's own round over the chats it waits for, or somebody who asked for this chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::adapters::browser) enum Asker { Requested, Background }

impl Asker {
    /// Pure: the asker a call names; a call that names none was asked for.
    pub(in crate::adapters::browser) fn of(params: &serde_json::Value) -> Self {
        if params["background"] == true { Self::Background } else { Self::Requested }
    }
    fn other(self) -> Self {
        match self { Self::Requested => Self::Background, Self::Background => Self::Requested }
    }
    /// Pure: a chat somebody asks for waits two minutes after failures, never the eight of the background round.
    fn failures(self, failures: u32) -> u32 {
        match self { Self::Requested => failures.min(1), Self::Background => failures }
    }
}

tokio::task_local! { static ASKER: Asker; }

/// Runs `work` as a call of `asker`.
pub(in crate::adapters::browser) async fn asked_by<T>(asker: Asker, work: impl Future<Output = T>) -> T {
    ASKER.scope(asker, work).await
}

/// The asker of the current call.
pub(super) fn asker() -> Asker {
    ASKER.try_with(|asker| *asker).unwrap_or(Asker::Requested)
}

/// Pure: how long a free slot is left to the other kind: only right after a read of the same kind, and while the other waits.
pub(super) fn yield_ms(last: Option<Asker>, asker: Asker, other_refused: Option<u64>, now: u64) -> u64 {
    if last != Some(asker) { return 0; }
    other_refused.map_or(0, |at| (at + WAITING_MS).saturating_sub(now)).min(GLOBAL_GAP_MS)
}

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
    /// Who read last in each profile, and when each kind was last refused only for want of a slot.
    last: HashMap<String, Asker>,
    refused: HashMap<(String, Asker), u64>,
}

fn book_slot() -> &'static Mutex<Book> {
    static BOOK: OnceLock<Mutex<Book>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

/// Ask to read `chat` of `profile` now for the asker of the current call; on `Ok` the read is booked.
pub(super) fn book(profile: &str, chat: &str, now: u64) -> Result<(), u64> {
    book_for(asker(), profile, chat, now)
}

fn book_for(asker: Asker, profile: &str, chat: &str, now: u64) -> Result<(), u64> {
    let Ok(mut book) = book_slot().lock() else { return Ok(()) };
    // A chat id is only unique within its profile.
    let chat = &format!("{profile}/{chat}");
    let failures = asker.failures(book.failures.get(chat.as_str()).copied().unwrap_or(0));
    let last_chat = book.chat.get(chat.as_str()).copied();
    let wait = wait_ms(book.profile.get(profile).copied(), last_chat, failures, now);
    let other_refused = book.refused.get(&(profile.to_owned(), asker.other())).copied();
    let wait = if wait > 0 { wait } else { yield_ms(book.last.get(profile).copied(), asker, other_refused, now) };
    if wait > 0 {
        // Only an asker whose chat is due waits for a slot; one that must wait for its own chat keeps nobody back.
        if wait_ms(None, last_chat, failures, now) == 0 {
            book.refused.insert((profile.to_owned(), asker), now);
        }
        return Err(wait);
    }
    book.refused.remove(&(profile.to_owned(), asker));
    book.last.insert(profile.to_owned(), asker);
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
    fn table_a_free_slot_is_left_to_the_other_kind_only_after_a_read_of_the_same_kind() {
        use Asker::*;
        for (last, asker, other_refused, now, expected) in [
            (None, Background, Some(1_000), 2_000, 0),
            (Some(Background), Background, None, 2_000, 0),
            (Some(Background), Background, Some(1_000), 2_000, 15_000),
            (Some(Background), Background, Some(1_000), 26_000, 5_000),
            (Some(Background), Background, Some(1_000), 31_000, 0),
            (Some(Background), Requested, Some(1_000), 2_000, 0),
            (Some(Requested), Requested, Some(1_000), 2_000, 15_000),
        ] {
            assert_eq!(yield_ms(last, asker, other_refused, now), expected, "{last:?} {asker:?} {other_refused:?} {now}");
        }
    }

    #[test]
    fn a_requested_chat_gets_the_next_slot_while_the_round_asks_all_the_time() {
        use Asker::*;
        let (p, start) = ("p-turns", 10_000_000);
        assert_eq!(book_for(Background, p, "b0", start), Ok(()));
        assert_eq!(book_for(Requested, p, "mine", start + 5_000), Err(10_000));
        // The round asks first when the slot opens, for a chat that is due: it is held back once.
        assert_eq!(book_for(Background, p, "b1", start + 15_000), Err(15_000));
        assert_eq!(book_for(Requested, p, "mine", start + 16_000), Ok(()));
        // And the round is not starved by another request.
        assert_eq!(book_for(Requested, p, "mine-2", start + 31_000), Err(14_000));
        assert_eq!(book_for(Background, p, "b1", start + 31_500), Ok(()));
        assert_eq!(book_for(Requested, p, "mine-2", start + 46_500), Ok(()));
    }

    #[test]
    fn failures_of_the_round_keep_a_requested_chat_waiting_two_minutes_at_most() {
        let (p, start) = ("p-asked", 20_000_000);
        assert_eq!(book_for(Asker::Background, p, "c", start), Ok(()));
        for _ in 0..3 { settle(p, "c", false); }
        assert_eq!(book_for(Asker::Background, p, "c", start + 60_000), Err(420_000));
        assert_eq!(book_for(Asker::Requested, p, "c", start + 60_000), Err(60_000));
        assert_eq!(book_for(Asker::Requested, p, "c", start + 120_000), Ok(()));
    }

    #[test]
    fn only_a_call_that_says_so_is_of_the_background_round() {
        use serde_json::json;
        assert_eq!(Asker::of(&json!({"id":"c","background":true})), Asker::Background);
        for params in [json!({"id":"c"}), json!({"id":"c","background":false}), json!(null)] {
            assert_eq!(Asker::of(&params), Asker::Requested, "{params}");
        }
    }

    #[test]
    fn the_same_chat_id_in_another_profile_is_another_chat() {
        assert_eq!(book("q-one", "same-chat", 500_000), Ok(()));
        assert_eq!(book("q-two", "same-chat", 500_001), Ok(()), "only the profile gap would apply across profiles, and these are different profiles");
    }
}
