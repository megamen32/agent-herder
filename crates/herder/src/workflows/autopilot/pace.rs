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
/// Longest pause after sweeps that could not read at all (the bridge or its tabs did not answer). Such a sweep
/// asked the provider for nothing, so a long outage must not keep the account unread after it ends.
pub const UNREAD_CAP_MS: u64 = 120_000;
/// Fewest milliseconds between two reads of the same idle chat. Interim throttle: reads hit the
/// provider until the reader is served from the page cache.
pub const CHAT_INTERVAL_MS: u64 = 300_000;
/// Fewest milliseconds between two reads of a chat the autopilot works through: every minute tick, with
/// room for a tick that starts early.
pub const ACTIVE_CHAT_INTERVAL_MS: u64 = 45_000;
/// While chats are worked through, the other known chats get the first read of a tick at least once in this time.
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
    /// Says nothing of the account: a duplicate tab the sweep skips, or a page that has not loaded its conversation.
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
/// escalates the exponential schedule (up to `CAP_MS` and `UNREAD_CAP_MS`); an unreadable chat next to a read one does not. A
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
    let pressure = readings.contains(&Reading::Pressure);
    if unread || pressure {
        let cap_ms = if pressure { CAP_MS } else { UNREAD_CAP_MS };
        let step = super::backoff::rate_limited(current, now_ms, BASE_MS, cap_ms, 0);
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
/// included, so a dead chat waits its interval too. A chat no read has reached yet has the shorter interval:
/// it may carry a new command, and its first read fails while its first turn still runs.
pub fn may_read(state: &Pace, chat: &str, now_ms: u64, active: bool) -> bool {
    let short = active || never_read(state, chat);
    attempt_stamps(state).get(chat).is_none_or(|last| now_ms >= last.saturating_add(chat_interval_ms(short)))
}

/// Pure: whether no read of the chat has succeeded yet.
fn never_read(state: &Pace, chat: &str) -> bool {
    !state.last_read_ms.contains_key(chat)
}

/// Pure: whether every read of the chat so far has failed.
pub fn only_failed(state: &Pace, chat: &str) -> bool {
    never_read(state, chat) && state.last_failed_ms.contains_key(chat)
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
/// never attempted chats use descending id (newest first); attempted ties use ascending id.
/// A chat listed twice is ordered once.
pub fn stalest_first(listed: &[String], last_read_ms: &BTreeMap<String, u64>) -> Vec<String> {
    let mut chats: Vec<String> = listed.to_vec();
    chats.sort();
    chats.dedup();
    chats.sort_by(|a, b| match (last_read_ms.get(a), last_read_ms.get(b)) {
        (None, None) => b.cmp(a),
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (Some(a_ms), Some(b_ms)) => a_ms.cmp(b_ms).then_with(|| a.cmp(b)),
    });
    chats
}

/// Pure: the one chat this tick may read. None when the account gap has not passed, or when no
/// listed chat is allowed by its own minimum interval. `active` lists the chats the autopilot works through:
/// they have the shorter interval and go first, except before a chat never seen (it may carry a new command)
/// and before the known chats' share (`IDLE_SHARE_MS`). Within each group the stalest allowed chat goes.
/// A chat whose reads all failed is still never seen, so it goes before the known chats; a failed read lets the
/// next chat go in the same tick, and one such chat is tried per tick, so dead chats cannot fill it.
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
    let retried = skipped.iter().any(|chat| only_failed(state, chat));
    let mut allowed: Vec<String> = stalest_first(listed, &stamps)
        .into_iter()
        .filter(|chat| !skipped.contains(chat) && may_read(state, chat, now_ms, active.contains(chat)))
        .filter(|chat| !(retried && only_failed(state, chat)))
        .collect();
    // A stable sort: the chats no read has reached go first, the never attempted ones before the failed ones.
    allowed.sort_by_key(|chat| !never_read(state, chat));
    let (working, others): (Vec<String>, Vec<String>) = allowed.into_iter().partition(|chat| active.contains(chat));
    let others_first = others.first().is_some_and(|chat| never_read(state, chat)) || share_due(state, now_ms, active);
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
#[path = "pace_tests.rs"]
mod tests;
