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
/// Fewest milliseconds between two reads of the same chat.
pub const CHAT_INTERVAL_MS: u64 = 60_000;

/// What one per-chat read (or the account listing) told the sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// The chat was read.
    Read,
    /// The chat has no open tab; nothing was read, but the browser answered.
    Absent,
    /// The provider or the bridge refused or dropped the read: rate pressure for the account.
    Pressure,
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

/// The stored pace of one account: its pause, the last read time of each chat it saw, and the last
/// read failure. Records written before `last_failure` existed decode with none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pace {
    #[serde(default)]
    pub backoff: Backoff,
    #[serde(default)]
    pub last_read_ms: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<FailureNote>,
}

/// Pure: the pause after one sweep. Any pressure escalates (a server `retry_after_ms` is honored
/// as given, otherwise the exponential schedule applies); a sweep with a read and no failure
/// resets it; anything else keeps the stored pause.
pub fn after_sweep(state: &Pace, now_ms: u64, readings: &[Reading], retry_after_ms: Option<u64>) -> Backoff {
    let current = state.backoff;
    if readings.contains(&Reading::Pressure) {
        return match retry_after_ms {
            Some(retry) => Backoff { failures: current.failures.saturating_add(1), until_ms: now_ms.saturating_add(retry) },
            None => super::backoff::rate_limited(current, now_ms, BASE_MS, CAP_MS, 0),
        };
    }
    let fully_read = readings.iter().any(|reading| matches!(reading, Reading::Read | Reading::Absent))
        && !readings.contains(&Reading::Failed);
    if fully_read { Backoff::default() } else { current }
}

/// Pure: the milliseconds left of the account pause, None when the account may read now.
pub fn wait_ms(state: &Pace, now_ms: u64) -> Option<u64> {
    (now_ms < state.backoff.until_ms).then(|| state.backoff.until_ms - now_ms)
}

/// Pure: whether a chat may be read now: at least `CHAT_INTERVAL_MS` after its last read.
pub fn may_read(state: &Pace, chat: &str, now_ms: u64) -> bool {
    state.last_read_ms.get(chat).is_none_or(|last| now_ms >= last.saturating_add(CHAT_INTERVAL_MS))
}

/// Pure: the pace after a sweep that attempted `read` chats out of `listed` chats. Attempts are
/// stamped with `now_ms`; entries of chats no longer listed are dropped.
pub fn record_reads(state: Pace, now_ms: u64, read: &[String], listed: &[String]) -> Pace {
    let mut last_read_ms: BTreeMap<String, u64> = state
        .last_read_ms
        .into_iter()
        .filter(|(chat, _)| listed.contains(chat))
        .collect();
    for chat in read.iter().filter(|chat| listed.contains(chat)) {
        last_read_ms.insert(chat.clone(), now_ms);
    }
    Pace { backoff: state.backoff, last_read_ms, last_failure: state.last_failure }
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
        let cases: Vec<(Pace, u64, Vec<Reading>, Option<u64>, Backoff)> = vec![
            // First pressure: one minute, then the state counts one failure.
            (pace(0, 0), 0, vec![Pressure], None, Backoff { failures: 1, until_ms: 60_000 }),
            // Second consecutive pressure doubles to two minutes.
            (pace(1, 60_000), 60_000, vec![Pressure], None, Backoff { failures: 2, until_ms: 180_000 }),
            // Third doubles to four minutes.
            (pace(2, 180_000), 180_000, vec![Pressure], None, Backoff { failures: 3, until_ms: 420_000 }),
            // The schedule is capped at thirty minutes.
            (pace(5, 0), 0, vec![Pressure], None, Backoff { failures: 6, until_ms: CAP_MS }),
            (pace(40, 0), 0, vec![Pressure], None, Backoff { failures: 41, until_ms: CAP_MS }),
            // Server retry hint is honored as given and still counts as a failure.
            (pace(0, 0), 1_000, vec![Pressure], Some(5_000), Backoff { failures: 1, until_ms: 6_000 }),
            (pace(3, 0), 0, vec![Pressure], Some(7_000_000), Backoff { failures: 4, until_ms: 7_000_000 }),
            // Pressure anywhere in the sweep escalates, even next to successful reads.
            (pace(1, 60_000), 60_000, vec![Read, Pressure], None, Backoff { failures: 2, until_ms: 180_000 }),
            // A fully successful sweep resets the schedule.
            (pace(2, 180_000), 200_000, vec![Read, Absent], None, Backoff::default()),
            (pace(2, 180_000), 200_000, vec![Read, Neutral], None, Backoff::default()),
            // Other failures and empty sweeps keep the stored pause.
            (pace(2, 180_000), 200_000, vec![Absent, Failed], None, pace(2, 180_000).backoff),
            (pace(2, 180_000), 200_000, vec![Neutral], None, pace(2, 180_000).backoff),
            (pace(2, 180_000), 200_000, vec![], None, pace(2, 180_000).backoff),
        ];
        for (state, now, readings, retry, expected) in cases {
            assert_eq!(after_sweep(&state, now, &readings, retry), expected, "state={state:?} readings={readings:?}");
        }
    }

    #[test]
    fn autopilot_pace_doubling_sequence_is_one_two_four_to_thirty_minutes() {
        let mut state = Pace::default();
        let mut pauses = Vec::new();
        let mut now = 0;
        for _ in 0..8 {
            let next = after_sweep(&state, now, &[Reading::Pressure], None);
            pauses.push((next.until_ms - now) / 60_000);
            now = next.until_ms;
            state.backoff = next;
        }
        assert_eq!(pauses, vec![1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(after_sweep(&state, now, &[Reading::Read], None), Backoff::default());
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
        let cases = [
            (Pace::default(), "a", 0, true),
            (with_reads(&[("a", 50_000)]), "a", 60_000, false),
            (with_reads(&[("a", 50_000)]), "a", 109_999, false),
            (with_reads(&[("a", 50_000)]), "a", 110_000, true),
            (with_reads(&[("a", 50_000)]), "b", 60_000, true),
        ];
        for (state, chat, now, expected) in cases {
            assert_eq!(may_read(&state, chat, now), expected, "state={state:?} chat={chat} now={now}");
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

    #[test]
    fn autopilot_pace_record_reads_keeps_the_failure_note() {
        let note = FailureNote { reason: "Transport".into(), at_ms: 5, chats: 1 };
        let state = Pace { last_failure: Some(note.clone()), ..Pace::default() };
        assert_eq!(record_reads(state, 90, &[], &[]).last_failure, Some(note));
    }
}
