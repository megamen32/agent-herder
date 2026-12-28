//! How often an unmounted chat may be read through a tab of ours. Each such read is a request to a
//! site that answers our requests with 429 (a cooldown of ten minutes up to 160, longer each time
//! it happens again), and the autopilot sweeps every bound chat every few seconds. So: at most one
//! such read per profile every `GLOBAL_GAP_MS`, and one per chat every `CHAT_GAP_MS`. A read that is
//! not due is refused with the time to wait, which the caller already understands as `RateLimited`.
//!
//! The callback scan asks for dozens of chats and took nearly every slot of a profile, so a chat somebody asked for was not
//! read for a quarter of an hour (live 25.12). The two kinds of askers therefore take turns: a slot that follows a read of
//! one kind is left to the other kind while that one is waiting.
//!
//! The round also asks the site as little as it can. Callbacks of old chats never settle, and it opened about 50 of them 180
//! times an hour; the site then answered the pages themselves with 429, and no chat of the account could be opened (live
//! 25.12). So each read of the round doubles its gap for that chat (a turn is noticed at most as late as it has already
//! lasted), it gets one slot in four minutes, and a page that got 429 silences it. One a minute ended in a 429 after eleven to
//! thirty pages, again after every restart, which forgets what was learned (live 26.12); so the round is slow from its start.
use std::{collections::HashMap, future::Future, sync::{Mutex, OnceLock}};

pub(super) const GLOBAL_GAP_MS: u64 = 15_000;
pub(super) const CHAT_GAP_MS: u64 = 60_000;
const TRACKED: usize = 512;
/// A chat whose reads keep failing is asked less and less often: its gap doubles per failure in a row, up to 8 times.
const MAX_DOUBLINGS: u32 = 3;

/// The round's gap for one chat doubles with each of its reads in a row: a minute at first, four hours at most.
const MAX_ROUND_DOUBLINGS: u32 = 8;
/// Reads of the round come this far apart, twice as far when a page got 429 within the last `SLOW_MS`. There is no
/// quick start: after every restart it opened six to ten old chats at once, and the site answered with 429 (live 26.12).
const ROUND_GAP_MS: u64 = 240_000;
const MAX_SLOW_DOUBLINGS: usize = 1;
const SLOW_MS: u64 = 6 * 3_600_000;
/// How long the round is silent after a page got 429: ten minutes, twice as long each time in a row, 160 at most.
const LIMITED_MS: u64 = 600_000;
const MAX_LIMIT_DOUBLINGS: u32 = 4;

/// Whether the site answered the page's own request for a chat with 429 ("We couldn't open this chat").
const PAGE_LIMITED_JS: &str = "/* herder.page-limited */ performance.getEntriesByType('resource').some(e => e.responseStatus === 429 && e.name.includes('/backend-api/conversation'))";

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
    /// Pure: whether a look at a tab counts as a use that keeps it open; herder's own round does not.
    pub(in crate::adapters::browser) fn uses_the_tab(self) -> bool {
        self == Self::Requested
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
pub(in crate::adapters::browser) fn asker() -> Asker {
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

/// Pure: the gap before the round reads the same chat again after `rounds` reads of it in a row.
fn round_gap_ms(rounds: u32) -> u64 {
    CHAT_GAP_MS << rounds.min(MAX_ROUND_DOUBLINGS)
}

/// Pure: how long the round is silent after the `limits`-th 429 in a row.
fn limited_ms(limits: u32) -> u64 {
    LIMITED_MS << limits.saturating_sub(1).min(MAX_LIMIT_DOUBLINGS)
}

/// Pure: how long the round waits for its own slot, given its last read, the times the site refused a page, and the end of
/// its silence.
fn round_wait_ms(last_read: Option<u64>, refused: &[u64], silent_until: Option<u64>, now: u64) -> u64 {
    let recent = refused.iter().filter(|at| now.saturating_sub(**at) < SLOW_MS).count();
    let slot = last_read.map_or(0, |at| (at + (ROUND_GAP_MS << recent.min(MAX_SLOW_DOUBLINGS))).saturating_sub(now));
    slot.max(silent_until.map_or(0, |until| until.saturating_sub(now)))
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
    /// Reads of the round: how many of each chat in a row, and when the last one was in each profile.
    rounds: HashMap<String, u32>,
    round_read: HashMap<String, u64>,
    /// The 429s of pages in a row in each profile, and until when the round is silent.
    limited: HashMap<String, (u32, u64)>,
    /// When pages of each profile got 429 (the last `SLOW_MS`).
    limits: HashMap<String, Vec<u64>>,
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
    let chat = format!("{profile}/{chat}");
    let seen = Seen {
        last_profile: book.profile.get(profile).copied(),
        last_chat: book.chat.get(&chat).copied(),
        failures: book.failures.get(&chat).copied().unwrap_or(0),
        last_asker: book.last.get(profile).copied(),
        other_refused: book.refused.get(&(profile.to_owned(), asker.other())).copied(),
        rounds: book.rounds.get(&chat).copied().unwrap_or(0),
        round_wait: round_wait_ms(book.round_read.get(profile).copied(), book.limits.get(profile).map_or(&[], Vec::as_slice), book.limited.get(profile).map(|(_, until)| *until), now),
    };
    match admit(asker, &seen, now) {
        Admission::Read => book.record(asker, profile, chat, now),
        Admission::Wait { ms, for_a_slot } => {
            if for_a_slot {
                book.refused.insert((profile.to_owned(), asker), now);
            }
            return Err(ms);
        }
    }
    Ok(())
}

/// What the book says of a profile and a chat when a read is asked for.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    last_profile: Option<u64>,
    last_chat: Option<u64>,
    failures: u32,
    last_asker: Option<Asker>,
    /// When the other kind of asker was last refused for want of a slot.
    other_refused: Option<u64>,
    /// Reads of this chat by the round in a row, and how long the round waits for its own slot.
    rounds: u32,
    round_wait: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Admission {
    Read,
    /// `for_a_slot`: the chat itself is due, only a slot is missing. Such an asker is waiting, and the other kind gives way to it;
    /// one that must wait for its own chat keeps nobody back.
    Wait { ms: u64, for_a_slot: bool },
}

/// Pure: whether a read by `asker` may start now.
fn admit(asker: Asker, seen: &Seen, now: u64) -> Admission {
    let failures = asker.failures(seen.failures);
    if asker == Asker::Background {
        let chat = seen.last_chat.map_or(0, |at| (at + round_gap_ms(seen.rounds)).saturating_sub(now));
        let ms = chat.max(seen.round_wait);
        // Such a wait keeps nobody back: only a missing slot of the profile makes the round a waiting asker.
        if ms > 0 { return Admission::Wait { ms: ms.max(wait_ms(seen.last_profile, seen.last_chat, failures, now)), for_a_slot: false }; }
    }
    let ms = match wait_ms(seen.last_profile, seen.last_chat, failures, now) {
        0 => yield_ms(seen.last_asker, asker, seen.other_refused, now),
        wait => wait,
    };
    if ms == 0 { Admission::Read } else { Admission::Wait { ms, for_a_slot: wait_ms(None, seen.last_chat, failures, now) == 0 } }
}

impl Book {
    fn record(&mut self, asker: Asker, profile: &str, chat: String, now: u64) {
        self.refused.remove(&(profile.to_owned(), asker));
        self.last.insert(profile.to_owned(), asker);
        if self.chat.len() >= TRACKED {
            self.chat.retain(|_, at| now.saturating_sub(*at) < round_gap_ms(MAX_ROUND_DOUBLINGS));
            let chats = &self.chat;
            self.failures.retain(|key, _| chats.contains_key(key));
            self.rounds.retain(|key, _| chats.contains_key(key));
        }
        match asker {
            Asker::Background => {
                *self.rounds.entry(chat.clone()).or_insert(0) += 1;
                self.round_read.insert(profile.to_owned(), now);
            }
            // Somebody wants this chat: it is alive, and the round follows it from the start again.
            Asker::Requested => { self.rounds.remove(&chat); }
        }
        self.profile.insert(profile.to_owned(), now);
        self.chat.insert(chat, now);
    }
}

/// The line of the log that names the chat of an open-tab read and who asked for it.
pub(super) fn asked_line(chat: &str) -> String {
    format!("chatgpt read-open asker={:?} chat={}", asker(), chat.get(..8).unwrap_or(chat))
}

/// The read just booked ended: a failure lengthens the chat's gap, a success restores it.
pub(super) fn settle(profile: &str, chat: &str, ok: bool) {
    let Ok(mut book) = book_slot().lock() else { return };
    let key = format!("{profile}/{chat}");
    if ok {
        if let Some(entry) = book.limited.get_mut(profile) { entry.0 = 0; }
        book.failures.remove(&key);
    } else {
        *book.failures.entry(key).or_insert(0) += 1;
    }
}

/// A page of `profile` got 429 at `now`: the round opens nothing for a while.
fn limited(profile: &str, now: u64) -> u64 {
    let Ok(mut book) = book_slot().lock() else { return 0 };
    let limits = book.limits.entry(profile.to_owned()).or_default();
    limits.retain(|at| now.saturating_sub(*at) < SLOW_MS);
    limits.push(now);
    let entry = book.limited.entry(profile.to_owned()).or_insert((0, 0));
    entry.0 += 1;
    let silent = limited_ms(entry.0);
    entry.1 = now + silent;
    silent
}

/// Edge: a page that did not load its chat is asked whether the site refused it with 429 (no request of ours).
pub(super) async fn note_page_limit(page: &mut super::Page, profile: &str, now: u64) {
    if page.connection().evaluate(PAGE_LIMITED_JS).await.ok().and_then(|value| value.as_bool()) == Some(true) {
        crate::adapters::chatgpt::diag_emit(&format!("chatgpt page got 429: the callback round is silent for {} s", limited(profile, now) / 1_000));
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
    fn table_the_round_asks_the_same_chat_less_and_less_often() {
        for (rounds, expected) in [(0, 60_000), (1, 120_000), (3, 480_000), (8, 15_360_000), (50, 15_360_000)] {
            assert_eq!(round_gap_ms(rounds), expected, "{rounds}");
        }
    }

    /// Live 25.12.2026: about 50 old chats whose callbacks never settle were opened 180 times an hour, until the site
    /// answered the pages themselves with 429 and no chat of the account could be opened or written to.
    #[test]
    fn a_round_over_fifty_old_chats_opens_few_of_them() {
        let (p, start) = ("p-old", 40_000_000);
        let opened = |from: u64, to: u64| (from..to).step_by(5).flat_map(|second| (0..50).map(move |chat| (second, chat)))
            .filter(|(second, chat)| book_for(Asker::Background, p, &format!("old-{chat}"), start + second * 1_000).is_ok()).count();
        let hours: Vec<usize> = (0..8).map(|hour| opened(hour * 3_600, (hour + 1) * 3_600)).collect();
        assert!(hours[0] <= 15, "{hours:?}");
        assert!(hours[7] <= 15, "{hours:?}");
    }

    #[test]
    fn table_the_round_keeps_its_distance_and_a_refused_page_doubles_it() {
        let (hour, now) = (3_600_000, 100_000_000);
        for (name, last_read, refused, silent_until, expected) in [
            ("nothing read yet", None, vec![], None, 0),
            ("a read just now", Some(now), vec![], None, 240_000),
            ("four minutes ago", Some(now - 240_000), vec![], None, 0),
            ("one 429 an hour ago", Some(now), vec![now - hour], None, 480_000),
            ("three", Some(now), vec![now - 2 * hour, now - hour, now - hour / 2], None, 480_000),
            ("five", Some(now), vec![now - hour; 5], None, 480_000),
            ("a 429 of last night", Some(now), vec![now - 7 * hour], None, 240_000),
            ("still silent", Some(now), vec![now - 1_000], Some(now + 599_000), 599_000),
        ] {
            assert_eq!(round_wait_ms(last_read, &refused, silent_until, now), expected, "{name}");
        }
    }

    /// Live 26.12.2026 08:37:30-08:39:05 MSK: the silence after a 429 had just ended, herder had been restarted at 08:26, and
    /// six old chats were opened within 83 s. The site answered the seventh page with 429 again.
    #[test]
    fn after_a_restart_and_after_a_silence_the_round_opens_old_chats_one_by_one() {
        let (p, start) = ("p-restart", 70_000_000);
        let opened = |from: u64, to: u64| (from..to).step_by(5).flat_map(|second| (0..50).map(move |chat| (second, chat)))
            .filter(|(second, chat)| book_for(Asker::Background, p, &format!("old-{chat}"), start + second * 1_000).is_ok()).count();
        assert_eq!(opened(0, 90), 1, "after the restart");
        limited(p, start + 90_000);
        assert_eq!(opened(90, 690), 0, "silent");
        assert_eq!(opened(690, 780), 1, "after the silence");
        assert!(opened(780, 4_380) <= 8, "an hour after one 429");
    }

    /// Live 26.12.2026 pro100: one old chat every 8 minutes and no 429 from 15:07 to 16:03 MSK; then herder was restarted at
    /// 16:04, forgot its slowdown, opened eleven in eleven minutes, and the site answered with 429.
    #[test]
    fn a_restart_does_not_hurry_the_round() {
        let (p, start) = ("p-restart-pace", 80_000_000);
        let opened = (0..660).step_by(5).filter(|second| book_for(Asker::Background, p, &format!("old-{second}"), start + second * 1_000).is_ok()).count();
        assert!(opened <= 3, "{opened} pages in the first eleven minutes");
    }

    #[test]
    fn a_chat_somebody_asked_for_is_followed_by_the_round_from_the_start_again() {
        let (p, start) = ("p-alive", 50_000_000);
        for at in [0, 240_000, 480_000] { assert_eq!(book_for(Asker::Background, p, "c", start + at), Ok(()), "{at}"); }
        assert_eq!(book_for(Asker::Background, p, "c", start + 540_000), Err(420_000));
        assert_eq!(book_for(Asker::Requested, p, "c", start + 540_000), Ok(()));
        assert_eq!(book_for(Asker::Background, p, "c", start + 720_000), Ok(()));
    }

    #[test]
    fn after_a_429_of_the_page_only_the_round_is_silent_and_longer_each_time() {
        let (p, start) = ("p-429", 60_000_000);
        limited(p, start);
        assert_eq!(book_for(Asker::Background, p, "a", start + 1_000), Err(599_000));
        assert_eq!(book_for(Asker::Requested, p, "a", start + 1_000), Ok(()), "somebody who asked is not refused");
        assert_eq!(book_for(Asker::Background, p, "a2", start + 600_000), Ok(()));
        limited(p, start + 610_000);
        assert_eq!(book_for(Asker::Background, p, "b", start + 611_000), Err(1_199_000));
        assert_eq!(book_for(Asker::Background, p, "b", start + 1_810_000), Ok(()));
        settle(p, "b", true);
        limited(p, start + 2_000_000);
        assert_eq!(book_for(Asker::Background, p, "d", start + 2_000_000), Err(600_000), "a page that loaded ends the row");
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
    fn table_a_read_is_admitted_or_told_how_long_and_what_it_waits_for() {
        use Asker::*;
        let wait = |ms, for_a_slot| Admission::Wait { ms, for_a_slot };
        let now = 1_000_000;
        for (name, asker, seen, expected) in [
            ("nothing read yet", Background, Seen::default(), Admission::Read),
            ("no slot, the chat is due", Requested, Seen { last_profile: Some(now - 5_000), ..Seen::default() }, wait(10_000, true)),
            ("a slot, the chat is not due", Background, Seen { last_chat: Some(now - 20_000), ..Seen::default() }, wait(40_000, false)),
            ("the free slot is left to the other kind", Background, Seen { last_asker: Some(Background), other_refused: Some(now - 1_000), ..Seen::default() }, wait(15_000, true)),
            ("the other kind read last", Requested, Seen { last_asker: Some(Background), other_refused: Some(now - 1_000), ..Seen::default() }, Admission::Read),
            ("a failing chat, asked for", Requested, Seen { last_chat: Some(now - 60_000), failures: 3, ..Seen::default() }, wait(60_000, false)),
            ("a failing chat, the round", Background, Seen { last_chat: Some(now - 60_000), failures: 3, ..Seen::default() }, wait(420_000, false)),
        ] {
            assert_eq!(admit(asker, &seen, now), expected, "{name}");
        }
    }

    #[test]
    fn a_requested_chat_gets_the_next_slot_while_the_round_asks_all_the_time() {
        use Asker::*;
        let (p, start) = ("p-turns", 10_000_000);
        assert_eq!(book_for(Background, p, "b0", start), Ok(()));
        assert_eq!(book_for(Requested, p, "mine", start + 5_000), Err(10_000));
        // The round asks first when the slot opens: it keeps its own distance.
        assert_eq!(book_for(Background, p, "b1", start + 15_000), Err(225_000));
        assert_eq!(book_for(Requested, p, "mine", start + 16_000), Ok(()));
        // And the round is not starved by requests that take every slot: once it is due, the next slot is its own.
        for (chat, at) in [("mine-2", 211_000), ("mine-3", 226_000), ("mine-4", 241_000)] {
            assert_eq!(book_for(Requested, p, chat, start + at), Ok(()), "{chat}");
        }
        assert_eq!(book_for(Background, p, "b1", start + 242_000), Err(14_000));
        assert_eq!(book_for(Requested, p, "mine-5", start + 256_000), Err(15_000));
        assert_eq!(book_for(Background, p, "b1", start + 256_500), Ok(()));
        assert_eq!(book_for(Requested, p, "mine-5", start + 271_500), Ok(()));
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
    fn only_a_requested_look_is_a_use_of_the_tab() {
        assert!(Asker::Requested.uses_the_tab());
        assert!(!Asker::Background.uses_the_tab());
    }

    #[test]
    fn the_same_chat_id_in_another_profile_is_another_chat() {
        assert_eq!(book("q-one", "same-chat", 500_000), Ok(()));
        assert_eq!(book("q-two", "same-chat", 500_001), Ok(()), "only the profile gap would apply across profiles, and these are different profiles");
    }
}
