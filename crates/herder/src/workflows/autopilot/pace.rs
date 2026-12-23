//! Per-account read pacing. Pure: a stored pace, readings and the clock go in, a decision or the
//! next pace comes out. No I/O happens here; `cron_state` stores the pace and `cron` runs the sweep.
use super::backoff::Backoff;
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// First pause after read pressure; each consecutive pressure doubles it.
pub const BASE_MS: u64 = 60_000;
/// Longest pause of the exponential schedule.
pub const CAP_MS: u64 = 1_800_000;
/// Fewest milliseconds between two reads of the same idle chat. Interim throttle: reads hit the
/// provider until the reader is served from the page cache.
pub const CHAT_INTERVAL_MS: u64 = 300_000;
/// Fewest milliseconds between two reads of a chat the autopilot works through: every minute tick, with
/// room for a tick that starts early.
pub const ACTIVE_CHAT_INTERVAL_MS: u64 = 45_000;
/// While chats are worked through, the other known chats get one read of the account in this time.
pub const IDLE_SHARE_MS: u64 = 300_000;

/// What one per-chat read (or the account listing) told the sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// The chat was read.
    Read,
    /// The chat has no open tab; nothing was read, but the browser answered.
    Absent,
    /// Transport failure of the bridge or the browser: a busy or dead tab when another chat was read in
    /// the same sweep, pressure for the account when nothing was read.
    Unread,
    /// The provider limited the rate: pressure for the account, which doubles the pause on each
    /// consecutive occurrence.
    Pressure,
    /// The provider or the owner refused for a cooldown that names its retry: the account waits
    /// exactly that long, and the refusal is not a failure of the account.
    Cooldown { retry_after_ms: u64 },
    /// A failure that is not pressure (account changed, wrong origin).
    Failed,
    /// Not a read failure (a duplicate tab is skipped by the sweep itself).
    Neutral,
}

/// The last read failure of an account: its short reason, the time it happened and how many chats it hit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureNote {
    pub reason: String,
    pub at_ms: u64,
    pub chats: usize,
}

/// The stored pace of one account: its pause, the last read time of each chat it saw, the last failed
/// read of each chat (a penalty, not a read of the account), and the last read failure. Records
/// written before `last_failure` or `last_failed_ms` existed decode with none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pace {
    #[serde(default)]
    pub backoff: Backoff,
    #[serde(default)]
    pub last_read_ms: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub last_failed_ms: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<FailureNote>,
}

/// Largest deterministic jitter added to a cooldown pause.
pub const JITTER_CAP_MS: u64 = 2_000;

/// Pure: the jitter added to a cooldown pause. It is at most a tenth of the retry and `JITTER_CAP_MS`,
/// and a fixed function of the sweep time and the retry, so the same inputs always give the same pause.
pub fn cooldown_jitter(now_ms: u64, retry_after_ms: u64) -> u64 {
    let cap = JITTER_CAP_MS.min(retry_after_ms / 10);
    if cap == 0 {
        return 0;
    }
    // SplitMix64 finaliser: spreads the sweep time over the jitter range.
    let mut mixed = now_ms.wrapping_add(0x9e37_79b9_7f4a_7c15);
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (mixed ^ (mixed >> 31)) % (cap + 1)
}

/// Pure: the instant a cooldown of `retry_after_ms` seen at `now_ms` ends, with its jitter.
fn cooldown_until(now_ms: u64, retry_after_ms: u64) -> u64 {
    now_ms.saturating_add(retry_after_ms).saturating_add(cooldown_jitter(now_ms, retry_after_ms))
}

/// Pure: the pause after one sweep. A rate limit, or a transport failure in a sweep that read nothing,
/// escalates the exponential schedule; an unreadable chat next to a read one does not. A
/// cooldown with a known retry pauses until that retry (the longest one of the sweep). When both
/// occur, the later of the two instants wins, but only the former counts as a failure. A sweep with a
/// read and no failure of the account resets the pause; anything else keeps the stored pause.
pub fn after_sweep(state: &Pace, now_ms: u64, readings: &[Reading]) -> Backoff {
    let current = state.backoff;
    let cooled_until = readings
        .iter()
        .filter_map(|reading| match reading {
            Reading::Cooldown { retry_after_ms } => Some(cooldown_until(now_ms, *retry_after_ms)),
            _ => None,
        })
        .max();
    let unread = readings.contains(&Reading::Unread) && !readings.contains(&Reading::Read);
    if unread || readings.contains(&Reading::Pressure) {
        let step = super::backoff::rate_limited(current, now_ms, BASE_MS, CAP_MS, 0);
        return Backoff { failures: step.failures, until_ms: cooled_until.map_or(step.until_ms, |until| until.max(step.until_ms)) };
    }
    if let Some(until_ms) = cooled_until {
        return Backoff { failures: current.failures, until_ms };
    }
    let fully_read = readings.iter().any(|reading| matches!(reading, Reading::Read | Reading::Absent))
        && !readings.contains(&Reading::Failed);
    if fully_read { Backoff::default() } else { current }
}

/// Pure: the milliseconds left of the account pause, None when the account may read now.
pub fn wait_ms(state: &Pace, now_ms: u64) -> Option<u64> {
    (now_ms < state.backoff.until_ms).then(|| state.backoff.until_ms - now_ms)
}

/// Pure: the fewest milliseconds between two reads of one chat: shorter while the chat has an open
/// autopilot run.
pub fn chat_interval_ms(active: bool) -> u64 {
    if active { ACTIVE_CHAT_INTERVAL_MS } else { CHAT_INTERVAL_MS }
}

/// Pure: the latest attempt of each chat, a read or a failed read, by chat id.
pub fn attempt_stamps(state: &Pace) -> BTreeMap<String, u64> {
    let mut stamps: BTreeMap<String, u64> = BTreeMap::new();
    for (chat, at) in state.last_read_ms.iter().chain(&state.last_failed_ms) {
        let latest = stamps.entry(chat.clone()).or_insert(*at);
        *latest = (*latest).max(*at);
    }
    stamps
}

/// Pure: whether a chat may be read now: at least its interval after its last attempt, a failed one
/// included, so a dead chat waits its interval too.
pub fn may_read(state: &Pace, chat: &str, now_ms: u64, active: bool) -> bool {
    attempt_stamps(state).get(chat).is_none_or(|last| now_ms >= last.saturating_add(chat_interval_ms(active)))
}

/// Fewest milliseconds between two chat reads of one account, whichever chat is read: one read per minute
/// tick, with room for a tick that starts early. A read takes what the open tab's page already loaded and
/// sends no request of its own (`browser::throttle::read_cache_only`).
pub const READ_GAP_MS: u64 = 45_000;

/// Pure: the earliest instant the next chat read of an account may start. An account that has not
/// read yet may start at once; otherwise the read waits `READ_GAP_MS` after the last one.
pub fn next_read_at(last_read_ms: Option<u64>, now_ms: u64) -> u64 {
    last_read_ms.map_or(now_ms, |last| now_ms.max(last.saturating_add(READ_GAP_MS)))
}

/// Pure: the listed chats in read order: never attempted first, then the least recently attempted;
/// ties keep the chat id order. A chat listed twice is ordered once.
pub fn stalest_first(listed: &[String], last_read_ms: &BTreeMap<String, u64>) -> Vec<String> {
    let mut chats: Vec<String> = listed.to_vec();
    chats.sort();
    chats.dedup();
    // A stable sort keeps the id order inside each key: never read sorts first, then the oldest read.
    chats.sort_by_key(|chat| last_read_ms.get(chat).map_or((0, 0), |last| (1, *last)));
    chats
}

/// Pure: the one chat this tick may read. None when the account gap has not passed, or when no
/// listed chat is allowed by its own minimum interval. `active` lists the chats the autopilot works through:
/// they have the shorter interval and go first, except before a chat never seen (it may carry a new command)
/// and before the known chats' share (`IDLE_SHARE_MS`). Within each group the stalest allowed chat goes.
pub fn pick_read(listed: &[String], state: &Pace, now_ms: u64, active: &[String]) -> Option<String> {
    pick_read_skipping(listed, state, now_ms, active, &[])
}

/// Pure: `pick_read` without the `skipped` chats, which were already probed this tick without a read
/// (an absent tab). They are not stamped, so they stay stalest; skipping them lets the next chat go.
pub fn pick_read_skipping(listed: &[String], state: &Pace, now_ms: u64, active: &[String], skipped: &[String]) -> Option<String> {
    // Only successful reads hold the account gap: a failed chat read does not.
    let last_any = state.last_read_ms.values().copied().max();
    if next_read_at(last_any, now_ms) > now_ms {
        return None;
    }
    let stamps = attempt_stamps(state);
    let (working, others): (Vec<String>, Vec<String>) = stalest_first(listed, &stamps)
        .into_iter()
        .filter(|chat| !skipped.contains(chat) && may_read(state, chat, now_ms, active.contains(chat)))
        .partition(|chat| active.contains(chat));
    let others_first = others.first().is_some_and(|chat| !stamps.contains_key(chat)) || share_due(state, now_ms, active);
    let (first, second) = if others_first { (others, working) } else { (working, others) };
    first.into_iter().chain(second).next()
}

/// Pure: whether the chats outside `active` have waited for their share of the reads.
fn share_due(state: &Pace, now_ms: u64, active: &[String]) -> bool {
    let last = state.last_read_ms.iter().filter(|(chat, _)| !active.contains(chat)).map(|(_, at)| *at).max();
    last.is_none_or(|last| now_ms >= last.saturating_add(IDLE_SHARE_MS))
}

/// Pure: the candidate chats that wait for a later tick: every candidate not touched this tick.
pub fn waiting_chats(candidates: &[String], touched: &[String]) -> Vec<String> {
    candidates.iter().filter(|chat| !touched.contains(chat)).cloned().collect()
}

/// Pure: the pace after a sweep that attempted `read` chats out of `listed` chats. Attempts are
/// stamped with `now_ms`; entries of chats no longer listed are dropped.
pub fn record_reads(state: Pace, now_ms: u64, read: &[String], listed: &[String]) -> Pace {
    let mut last_read_ms = keep_listed(state.last_read_ms, listed);
    for chat in read.iter().filter(|chat| listed.contains(chat)) {
        last_read_ms.insert(chat.clone(), now_ms);
    }
    Pace { backoff: state.backoff, last_read_ms, last_failed_ms: keep_listed(state.last_failed_ms, listed), last_failure: state.last_failure }
}

/// Pure: the pace after a sweep whose reads of `failed` chats failed, stamped with `now_ms` as a
/// penalty. The account read gap (`last_read_ms`) is not moved. Entries of unlisted chats are dropped.
pub fn record_failed(state: Pace, now_ms: u64, failed: &[String], listed: &[String]) -> Pace {
    let mut last_failed_ms = keep_listed(state.last_failed_ms, listed);
    for chat in failed.iter().filter(|chat| listed.contains(chat)) {
        last_failed_ms.insert(chat.clone(), now_ms);
    }
    Pace { last_failed_ms, ..state }
}

/// Pure: the stamps of the listed chats only.
fn keep_listed(stamps: BTreeMap<String, u64>, listed: &[String]) -> BTreeMap<String, u64> {
    stamps.into_iter().filter(|(chat, _)| listed.contains(chat)).collect()
}

/// Pure: the one warning line of an account that is paused. The last read failure, when stored,
/// is named with its time, so the pause still says why it started.
pub fn paused_warning(profile: &str, until_ms: u64, last: Option<&FailureNote>) -> String {
    let cause = last.map_or_else(String::new, |note| format!(" (last: {} at {})", note.reason, rfc3339(note.at_ms)));
    format!("autopilot account {profile}: paused until {} after read failures{cause}; no reads", rfc3339(until_ms))
}

/// Pure: a millisecond instant as RFC 3339 UTC, or the bare number when it is out of range.
fn rfc3339(ms: u64) -> String {
    i64::try_from(ms)
        .ok()
        .and_then(DateTime::from_timestamp_millis)
        .map_or_else(|| ms.to_string(), |time| time.to_rfc3339())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pace(failures: u32, until_ms: u64) -> Pace {
        Pace { backoff: Backoff { failures, until_ms }, ..Pace::default() }
    }

    fn with_reads(reads: &[(&str, u64)]) -> Pace {
        Pace { last_read_ms: reads.iter().map(|(c, t)| ((*c).to_owned(), *t)).collect(), ..Pace::default() }
    }

    #[test]
    fn autopilot_pace_after_sweep_table() {
        use Reading::*;
        let cases: Vec<(Pace, u64, Vec<Reading>, Backoff)> = vec![
            // First transport pressure: one minute, then the state counts one failure.
            (pace(0, 0), 0, vec![Pressure], Backoff { failures: 1, until_ms: 60_000 }),
            // Second consecutive transport pressure doubles to two minutes.
            (pace(1, 60_000), 60_000, vec![Pressure], Backoff { failures: 2, until_ms: 180_000 }),
            // Third doubles to four minutes.
            (pace(2, 180_000), 180_000, vec![Pressure], Backoff { failures: 3, until_ms: 420_000 }),
            // The schedule is capped at thirty minutes.
            (pace(5, 0), 0, vec![Pressure], Backoff { failures: 6, until_ms: CAP_MS }),
            (pace(40, 0), 0, vec![Pressure], Backoff { failures: 41, until_ms: CAP_MS }),
            // One chat whose tab could not be read says nothing about the account when another chat was read.
            (pace(0, 0), 1_000, vec![Unread, Read], Backoff::default()),
            (pace(1, 60_000), 60_000, vec![Unread, Unread, Read], Backoff::default()),
            // A sweep that read nothing at all is pressure: the browser itself may be gone.
            (pace(0, 0), 0, vec![Unread], Backoff { failures: 1, until_ms: 60_000 }),
            (pace(1, 60_000), 60_000, vec![Unread, Failed], Backoff { failures: 2, until_ms: 180_000 }),
            // A rate limit in the sweep escalates, even next to successful reads.
            (pace(1, 60_000), 60_000, vec![Read, Pressure], Backoff { failures: 2, until_ms: 180_000 }),
            // A cooldown with a known retry pauses until that retry and does not count as a failure.
            (pace(0, 0), 1_000, vec![Cooldown { retry_after_ms: 240_000 }], Backoff { failures: 0, until_ms: 241_000 + cooldown_jitter(1_000, 240_000) }),
            (pace(3, 0), 0, vec![Cooldown { retry_after_ms: 240_000 }], Backoff { failures: 3, until_ms: 240_000 + cooldown_jitter(0, 240_000) }),
            // Several cooldowns: the longest retry wins; still no failure counted.
            (pace(2, 0), 0, vec![Cooldown { retry_after_ms: 5_000 }, Cooldown { retry_after_ms: 7_000_000 }], Backoff { failures: 2, until_ms: 7_000_000 + cooldown_jitter(0, 7_000_000) }),
            // Mixed: the larger of the exponential pause and the cooldown; only transport counts.
            (pace(1, 60_000), 60_000, vec![Pressure, Cooldown { retry_after_ms: 10_000 }], Backoff { failures: 2, until_ms: 180_000 }),
            (pace(1, 60_000), 60_000, vec![Pressure, Cooldown { retry_after_ms: 600_000 }], Backoff { failures: 2, until_ms: 660_000 + cooldown_jitter(60_000, 600_000) }),
            // A cooldown after a successful read is still a cooldown, not a success.
            (pace(2, 180_000), 200_000, vec![Read, Cooldown { retry_after_ms: 30_000 }], Backoff { failures: 2, until_ms: 230_000 + cooldown_jitter(200_000, 30_000) }),
            // A fully successful sweep resets the schedule.
            (pace(2, 180_000), 200_000, vec![Read, Absent], Backoff::default()),
            (pace(2, 180_000), 200_000, vec![Read, Neutral], Backoff::default()),
            // Other failures and empty sweeps keep the stored pause.
            (pace(2, 180_000), 200_000, vec![Absent, Failed], pace(2, 180_000).backoff),
            (pace(2, 180_000), 200_000, vec![Neutral], pace(2, 180_000).backoff),
            (pace(2, 180_000), 200_000, vec![], pace(2, 180_000).backoff),
        ];
        for (state, now, readings, expected) in cases {
            assert_eq!(after_sweep(&state, now, &readings), expected, "state={state:?} readings={readings:?}");
        }
    }

    #[test]
    fn autopilot_pace_cooldown_jitter_is_deterministic_small_and_bounded() {
        for (now, retry) in [(0, 0), (0, 5_000), (123, 240_000), (u64::MAX - 1, 240_000), (9, 7_000_000)] {
            let jitter = cooldown_jitter(now, retry);
            assert_eq!(jitter, cooldown_jitter(now, retry), "same inputs, same jitter");
            assert!(jitter <= JITTER_CAP_MS, "jitter {jitter} for retry {retry}");
            assert!(jitter <= retry / 10, "jitter {jitter} is at most a tenth of retry {retry}");
        }
        assert_eq!(cooldown_jitter(0, 0), 0, "no retry, no jitter");
        assert_eq!(cooldown_jitter(0, 1_000_000), cooldown_jitter(0, 1_000_000));
    }

    #[test]
    fn autopilot_pace_cooldown_pause_saturates_at_the_clock_limit() {
        let next = after_sweep(&pace(0, 0), u64::MAX - 5, &[Reading::Cooldown { retry_after_ms: u64::MAX }]);
        assert_eq!(next.until_ms, u64::MAX);
        assert_eq!(next.failures, 0);
    }

    #[test]
    fn autopilot_pace_doubling_sequence_is_one_two_four_to_thirty_minutes() {
        let mut state = Pace::default();
        let mut pauses = Vec::new();
        let mut now = 0;
        for _ in 0..8 {
            let next = after_sweep(&state, now, &[Reading::Pressure]);
            pauses.push((next.until_ms - now) / 60_000);
            now = next.until_ms;
            state.backoff = next;
        }
        assert_eq!(pauses, vec![1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(after_sweep(&state, now, &[Reading::Read]), Backoff::default());
    }

    #[test]
    fn autopilot_pace_wait_table() {
        let cases = [
            (Pace::default(), 0, None),
            (pace(1, 1000), 999, Some(1)),
            (pace(1, 1000), 1000, None),
            (pace(1, 1000), 5000, None),
        ];
        for (state, now, expected) in cases {
            assert_eq!(wait_ms(&state, now), expected, "state={state:?} now={now}");
        }
    }

    #[test]
    fn autopilot_pace_per_chat_minimum_interval_table() {
        // (state, chat, now, chat has an open run, expected)
        let cases = [
            (Pace::default(), "a", 0, false, true),
            (with_reads(&[("a", 50_000)]), "a", 60_000, false, false),
            (with_reads(&[("a", 50_000)]), "a", 349_999, false, false),
            (with_reads(&[("a", 50_000)]), "a", 350_000, false, true),
            (with_reads(&[("a", 50_000)]), "b", 60_000, false, true),
            // A chat with an open run is read again on the next minute tick.
            (with_reads(&[("a", 50_000)]), "a", 94_999, true, false),
            (with_reads(&[("a", 50_000)]), "a", 95_000, true, true),
            (with_reads(&[("a", 50_000)]), "b", 60_000, true, true),
        ];
        for (state, chat, now, active, expected) in cases {
            assert_eq!(may_read(&state, chat, now, active), expected, "state={state:?} chat={chat} now={now}");
        }
    }

    #[test]
    fn autopilot_pace_record_reads_stamps_attempts_and_drops_unlisted_chats() {
        let listed = vec!["a".to_owned(), "c".to_owned()];
        let read = vec!["a".to_owned()];
        let next = record_reads(with_reads(&[("a", 1), ("b", 2)]), 90, &read, &listed);
        assert_eq!(next.last_read_ms, BTreeMap::from([("a".to_owned(), 90)]));
        assert_eq!(next.backoff, Backoff::default());
    }

    #[test]
    fn autopilot_pace_paused_warning_table() {
        let note = FailureNote { reason: "Transport: read timed out after 60 s".into(), at_ms: 30_000, chats: 2 };
        let cases: Vec<(u64, Option<&FailureNote>, &str)> = vec![
            (
                60_000,
                None,
                "autopilot account maha: paused until 1970-01-01T00:01:00+00:00 after read failures; no reads",
            ),
            (
                60_000,
                Some(&note),
                "autopilot account maha: paused until 1970-01-01T00:01:00+00:00 after read failures (last: Transport: read timed out after 60 s at 1970-01-01T00:00:30+00:00); no reads",
            ),
        ];
        for (until_ms, last, expected) in cases {
            assert_eq!(paused_warning("maha", until_ms, last), expected, "last={last:?}");
        }
    }

    #[test]
    fn autopilot_pace_failure_note_is_omitted_until_set_and_old_records_decode_without_it() {
        let old: Pace = serde_json::from_value(serde_json::json!({"backoff": {"failures": 1, "until_ms": 5}, "last_read_ms": {}})).unwrap();
        assert_eq!(old.last_failure, None);
        let idle = serde_json::to_value(Pace::default()).unwrap();
        assert!(idle.get("last_failure").is_none(), "{idle}");
    }

    fn ids(chats: &[&str]) -> Vec<String> {
        chats.iter().map(|chat| (*chat).to_owned()).collect()
    }

    #[test]
    fn autopilot_pace_next_read_at_table() {
        let cases: Vec<(Option<u64>, u64, u64)> = vec![
            (None, 0, 0),
            (None, 90_000, 90_000),
            (Some(50_000), 60_000, 95_000),
            (Some(50_000), 94_999, 95_000),
            (Some(50_000), 95_000, 95_000),
            (Some(50_000), 200_000, 200_000),
            (Some(u64::MAX - 1), 0, u64::MAX),
        ];
        for (last, now, expected) in cases {
            assert_eq!(next_read_at(last, now), expected, "last={last:?} now={now}");
        }
        assert_eq!(READ_GAP_MS, 45_000);
    }

    #[test]
    fn autopilot_pace_stalest_first_table() {
        let stamps = |reads: &[(&str, u64)]| -> BTreeMap<String, u64> { reads.iter().map(|(c, t)| ((*c).to_owned(), *t)).collect() };
        let cases: Vec<(Vec<&str>, Vec<(&str, u64)>, Vec<&str>)> = vec![
            (vec![], vec![], vec![]),
            (vec!["c", "a", "b"], vec![], vec!["a", "b", "c"]),
            (vec!["a", "b", "c"], vec![("a", 300), ("b", 100), ("c", 200)], vec!["b", "c", "a"]),
            (vec!["a", "b", "c"], vec![("a", 100), ("c", 50)], vec!["b", "c", "a"]),
            (vec!["a", "b", "a"], vec![("a", 10)], vec!["b", "a"]),
            (vec!["a", "b"], vec![("a", 5), ("b", 5)], vec!["a", "b"]),
        ];
        for (listed, reads, expected) in cases {
            let got = stalest_first(&ids(&listed), &stamps(&reads));
            assert_eq!(got, ids(&expected), "listed={listed:?} reads={reads:?}");
        }
    }

    #[test]
    fn autopilot_pace_pick_read_table() {
        let listed = ids(&["a", "b", "c"]);
        let state = |reads: &[(&str, u64)]| with_reads(reads);
        let none: &[String] = &[];
        let cases: Vec<(Pace, u64, Option<&str>)> = vec![
            // Nothing read yet: the first chat in id order.
            (Pace::default(), 0, Some("a")),
            // Inside the account gap after any read: no chat at all, whatever their own times.
            (state(&[("a", 0)]), 44_999, None),
            // The gap passed: the stalest chat (never read beats read; then least recent).
            (state(&[("a", 0)]), 45_000, Some("b")),
            (state(&[("a", 100_000), ("b", 90_000)]), 220_000, Some("c")),
            (state(&[("a", 10_000), ("b", 20_000), ("c", 30_000)]), 310_000, Some("a")),
            // Every chat was read recently: the gap has passed, but no chat has its interval yet.
            (state(&[("a", 30_000), ("b", 40_000), ("c", 40_000)]), 170_000, None),
            (state(&[("a", 30_000), ("b", 40_000), ("c", 40_000)]), 329_999, None),
            (state(&[("a", 30_000), ("b", 40_000), ("c", 40_000)]), 330_000, Some("a")),
        ];
        for (pace, now, expected) in cases {
            assert_eq!(pick_read(&listed, &pace, now, none).as_deref(), expected, "pace={pace:?} now={now}");
        }
        assert_eq!(pick_read(&[], &Pace::default(), 0, none), None, "no listed chat, nothing to read");
    }

    #[test]
    fn autopilot_pace_pick_read_skipping_table() {
        let listed = ids(&["a", "b", "c"]);
        let none: &[String] = &[];
        let cases: Vec<(Pace, u64, Vec<&str>, Option<&str>)> = vec![
            // Nothing skipped: the stalest chat, as pick_read.
            (Pace::default(), 0, vec![], Some("a")),
            // A probed absent chat is passed over; the next stalest chat is picked in the same tick.
            (Pace::default(), 0, vec!["a"], Some("b")),
            (Pace::default(), 0, vec!["a", "b"], Some("c")),
            (Pace::default(), 0, vec!["a", "b", "c"], None),
            // The account gap still holds, whatever is skipped.
            (with_reads(&[("a", 0)]), 44_999, vec!["a"], None),
            // A chat skipped at the gap's end is still stalest for the next tick: nothing was stamped.
            (with_reads(&[("b", 0)]), 45_000, vec!["a"], Some("c")),
            (with_reads(&[("b", 0), ("c", 0)]), 45_000, vec!["a"], None),
        ];
        for (state, now, skipped, expected) in cases {
            let skipped = ids(&skipped);
            assert_eq!(pick_read_skipping(&listed, &state, now, none, &skipped).as_deref(), expected, "state={state:?} now={now} skipped={skipped:?}");
        }
    }

    #[test]
    fn autopilot_pace_pick_read_gives_an_open_run_its_shorter_interval() {
        let listed = ids(&["a", "b"]);
        let both_read_at_zero = with_reads(&[("a", 0), ("b", 0)]);
        let cases: Vec<(Vec<&str>, u64, Option<&str>)> = vec![
            // On the next minute tick: only a chat with an open run is allowed.
            (vec![], 45_000, None),
            (vec!["a"], 45_000, Some("a")),
            (vec!["b"], 45_000, Some("b")),
            (vec!["a", "b"], 45_000, Some("a")),
            (vec!["b"], 44_999, None),
            // Five minutes after the reads every chat is allowed; the stalest, then the id order.
            (vec![], 300_000, Some("a")),
        ];
        for (active, now, expected) in cases {
            let active = ids(&active);
            assert_eq!(pick_read(&listed, &both_read_at_zero, now, &active).as_deref(), expected, "active={active:?} now={now}");
        }
    }

    /// A run among a dozen old chats (23.12: it was read once in twenty minutes).
    #[test]
    fn autopilot_pace_a_run_is_read_before_the_old_chats_and_never_starves_them() {
        let old: Vec<String> = (0..12).map(|n| format!("old-{n:02}")).collect();
        let listed: Vec<String> = old.iter().cloned().chain(["run".to_owned()]).collect();
        let seen: Vec<(&str, u64)> = listed.iter().map(|chat| (chat.as_str(), 0)).collect();
        let mut state = with_reads(&seen);
        let mut reads = Vec::new();
        for minute in 6..=16 {
            let now = minute * 60_000;
            let chat = pick_read(&listed, &state, now, &ids(&["run"])).expect("a chat is due every minute");
            state = record_reads(state, now, &[chat.clone()], &listed);
            reads.push(chat);
        }
        let run = "run";
        assert_eq!(reads, ids(&["old-00", run, run, run, run, "old-01", run, run, run, run, "old-02"]));

        // A chat seen for the first time may carry a new command: it goes before the run.
        let listed = ids(&["new", "run"]);
        let state = with_reads(&[("run", 0)]);
        assert_eq!(pick_read(&listed, &state, READ_GAP_MS, &ids(&["run"])).as_deref(), Some("new"));
    }

    #[test]
    fn autopilot_pace_chat_interval_table() {
        assert_eq!(chat_interval_ms(false), 300_000);
        assert_eq!(chat_interval_ms(true), 45_000);
    }

    #[test]
    fn autopilot_pace_waiting_chats_table() {
        let candidates = ids(&["a", "b", "c"]);
        assert_eq!(waiting_chats(&candidates, &ids(&["b"])), ids(&["a", "c"]));
        assert_eq!(waiting_chats(&candidates, &ids(&["a", "b"])), ids(&["c"]));
        assert_eq!(waiting_chats(&candidates, &[]), ids(&["a", "b", "c"]));
        assert_eq!(waiting_chats(&[], &[]), Vec::<String>::new());
    }

    #[test]
    fn autopilot_pace_record_reads_keeps_the_failure_note() {
        let note = FailureNote { reason: "Transport".into(), at_ms: 5, chats: 1 };
        let state = Pace { last_failure: Some(note.clone()), ..Pace::default() };
        assert_eq!(record_reads(state, 90, &[], &[]).last_failure, Some(note));
    }

    fn failed_at(reads: &[(&str, u64)]) -> Pace {
        Pace { last_failed_ms: reads.iter().map(|(c, t)| ((*c).to_owned(), *t)).collect(), ..Pace::default() }
    }

    #[test]
    fn autopilot_pace_attempt_stamps_take_the_latest_of_read_and_failed() {
        let cases: Vec<(Pace, Vec<(&str, u64)>)> = vec![
            (Pace::default(), vec![]),
            (with_reads(&[("a", 5)]), vec![("a", 5)]),
            (failed_at(&[("a", 7)]), vec![("a", 7)]),
            (Pace { last_read_ms: with_reads(&[("a", 9)]).last_read_ms, ..failed_at(&[("a", 7), ("b", 3)]) }, vec![("a", 9), ("b", 3)]),
            (Pace { last_read_ms: with_reads(&[("a", 2)]).last_read_ms, ..failed_at(&[("a", 7)]) }, vec![("a", 7)]),
        ];
        for (state, expected) in cases {
            let want: BTreeMap<String, u64> = expected.iter().map(|(c, t)| ((*c).to_owned(), *t)).collect();
            assert_eq!(attempt_stamps(&state), want, "state={state:?}");
        }
    }

    #[test]
    fn autopilot_pace_failed_chat_waits_its_interval_and_is_not_the_account_gap() {
        let listed = ids(&["a", "b", "c"]);
        let none: &[String] = &[];
        let cases: Vec<(Pace, u64, Option<&str>)> = vec![
            // A failed chat is attempted last: the never-read chats go first.
            (failed_at(&[("a", 0)]), 0, Some("b")),
            // Only a successful read holds the account gap: a failed read alone does not.
            (failed_at(&[("a", 0)]), 1, Some("b")),
            // A successful read of b holds the gap, whatever the failed read of a.
            (Pace { last_read_ms: with_reads(&[("b", 0)]).last_read_ms, ..failed_at(&[("a", 0)]) }, 44_999, None),
            (Pace { last_read_ms: with_reads(&[("b", 0)]).last_read_ms, ..failed_at(&[("a", 0)]) }, 45_000, Some("c")),
            // c is read too: a waits its own interval (five minutes after its failed read), then goes.
            (Pace { last_read_ms: with_reads(&[("b", 0), ("c", 0)]).last_read_ms, ..failed_at(&[("a", 0)]) }, 45_000, None),
            (Pace { last_read_ms: with_reads(&[("b", 0), ("c", 0)]).last_read_ms, ..failed_at(&[("a", 0)]) }, 300_000, Some("a")),
        ];
        for (state, now, expected) in cases {
            assert_eq!(pick_read(&listed, &state, now, none).as_deref(), expected, "state={state:?} now={now}");
        }
    }

    #[test]
    fn autopilot_pace_record_failed_stamps_penalties_and_keeps_the_read_gap() {
        let listed = ids(&["a", "b", "c"]);
        // (state, failed chats, expected failed stamps, expected read stamps)
        let cases: Vec<(Pace, Vec<&str>, Vec<(&str, u64)>, Vec<(&str, u64)>)> = vec![
            // A failed chat is stamped as a penalty; no read time moves.
            (with_reads(&[("b", 10)]), vec!["a"], vec![("a", 50)], vec![("b", 10)]),
            // A later failure overwrites the penalty of the same chat.
            (failed_at(&[("a", 1)]), vec!["a"], vec![("a", 50)], vec![]),
            // Nothing failed: the stored penalties are kept.
            (failed_at(&[("a", 1)]), vec![], vec![("a", 1)], vec![]),
            // A chat no longer listed drops out of the penalties; its read stamp is not touched here.
            (failed_at(&[("z", 4)]), vec!["a"], vec![("a", 50)], vec![]),
        ];
        for (state, failed, want_failed, want_read) in cases {
            let next = record_failed(state.clone(), 50, &ids(&failed), &listed);
            let want_failed: BTreeMap<String, u64> = want_failed.iter().map(|(c, t)| ((*c).to_owned(), *t)).collect();
            let want_read: BTreeMap<String, u64> = want_read.iter().map(|(c, t)| ((*c).to_owned(), *t)).collect();
            assert_eq!(next.last_failed_ms, want_failed, "state={state:?} failed={failed:?}");
            assert_eq!(next.last_read_ms, want_read, "state={state:?} failed={failed:?}");
        }
    }

    #[test]
    fn autopilot_pace_record_reads_drops_failed_penalties_of_unlisted_chats() {
        let listed = ids(&["a"]);
        let next = record_reads(failed_at(&[("a", 1), ("gone", 2)]), 90, &[], &listed);
        assert_eq!(next.last_failed_ms, BTreeMap::from([("a".to_owned(), 1)]));
    }
}
