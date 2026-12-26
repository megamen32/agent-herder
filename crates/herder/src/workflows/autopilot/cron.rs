//! Cron discovery tick. Gate and pacing decisions are pure (`pace`); the edge only calls the
//! read-only discovery path, which observes already-open chatgpt.com/c/{id} tabs.
//! It never creates a tab, navigates, or sends its own requests. Each account has its own pace:
//! a pause after read pressure or a cooldown that names its retry, and the last read time of each chat.
use super::{
    ChatRecord,
    backoff::Backoff,
    baseline::Baseline,
    cron_state::PaceStore,
    discovery::{self, Discovery, is_failed_read},
    failure_text,
    pace::{self, FailureNote, Pace, Reading},
    visibility,
};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive::{ConversationSnapshot, PassiveError};
use crate::application::browser_chat_parent::BrowserMcp;
use std::{collections::BTreeMap, io, sync::Arc};

/// One sweep at a time in this process. A tick loads its pace, reads and saves the pace; a second tick
/// that started meanwhile would load the same stale pace and read the same chats in parallel.
/// Production passes this turn to `tick`; tests pass their own, so they never share it.
pub static SWEEP_TURN: std::sync::LazyLock<tokio::sync::Mutex<()>> = std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Pause bounds of the chat-run rate limit (`tick_loop`); the sweep pacing uses `pace::BASE_MS`.
pub const RATE_BASE_MS: u64 = 60_000;
pub const RATE_CAP_MS: u64 = 900_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Off,
    Wait { until_ms: u64 },
    Run,
}

/// Off unless the flag is on; otherwise run only when the account's pause has passed.
pub fn gate(enabled: bool, pace: &Pace, now_ms: u64) -> Gate {
    match (enabled, pace::wait_ms(pace, now_ms)) {
        (false, _) => Gate::Off,
        (true, None) => Gate::Run,
        (true, Some(remaining)) => Gate::Wait { until_ms: now_ms.saturating_add(remaining) },
    }
}

/// Pure: what one per-chat result says about the account. Transport is an unread chat; a cooldown
/// with its retry waits that long; a duplicate tab is not a failure of the read.
pub fn reading(result: &Result<Option<ConversationSnapshot>, PassiveError>) -> Reading {
    match result {
        Ok(Some(_)) => Reading::Read,
        Ok(None) => Reading::Absent,
        Err(error) => error_reading(error),
    }
}

/// Pure: the reading of a failed read or listing.
pub fn error_reading(error: &PassiveError) -> Reading {
    match error {
        PassiveError::RateLimited(Some(retry_after_ms)) => Reading::Cooldown { retry_after_ms: *retry_after_ms },
        PassiveError::RateLimited(None) => Reading::Pressure,
        PassiveError::Transport => Reading::Unread,
        PassiveError::Duplicate | PassiveError::NoData => Reading::Neutral,
        PassiveError::AccountChanged => Reading::Failed,
    }
}

#[derive(Debug)]
pub struct Found {
    pub profile: String,
    /// None when the account-level listing itself failed.
    pub chat: Option<String>,
    pub result: Result<Option<ConversationSnapshot>, PassiveError>,
    /// The bridge detail of a failed account listing, or the wait that ran out of a chat read.
    pub detail: Option<String>,
}

#[derive(Debug)]
pub struct Sweep {
    /// The account pause after this sweep; a deadline after now means the account is paused.
    pub backoff: Backoff,
    pub found: Vec<Found>,
    /// Chats the listing named (read or duplicate), throttled ones included.
    pub listed: usize,
    /// The last read failure of the account, as stored in its pace after this sweep.
    pub last_failure: Option<FailureNote>,
    /// Listed chats this sweep did not read: they wait for a later tick (one chat is read per tick).
    pub waiting: Vec<String>,
    /// The clock read after the sweep turn was taken: the instant the account pause is judged at.
    pub at_ms: u64,
}

/// Pure: whether the account is still paused when the sweep ends. Judged at the sweep's own clock
/// (`at_ms`, read under the turn), not at a clock read before the turn was waited for.
pub fn paused_after_sweep(sweep: &Sweep) -> bool {
    paused_at(&sweep.backoff, sweep.at_ms)
}

/// Pure: whether the pause `backoff` still holds the account at `at_ms`.
pub fn paused_at(backoff: &Backoff, at_ms: u64) -> bool {
    backoff.until_ms > at_ms
}

/// Pure: whether a chat's reading is settled by a sweep that leaves the account paused or not. The pause
/// holds the account's next reads, not the reads this sweep already made: a paused account still settles
/// the chats read successfully in it, and nothing else.
pub fn settles(paused: bool, result: &Result<Option<ConversationSnapshot>, PassiveError>) -> bool {
    !paused || matches!(result, Ok(Some(_)))
}

/// Pure: the baseline a sweep saves. A paused account saves none; its first listed sweep stays unsaved,
/// so the next unpaused listed sweep creates the baseline. The unsaved baseline still judges the settles.
pub fn baseline_to_save(paused: bool, fresh: Option<Baseline>) -> Option<Baseline> {
    if paused { None } else { fresh }
}

/// Pure: whether the sweep needs the roles and the ask runs to settle a chat. An unpaused sweep always
/// does. A paused one does only when it reads a chat successfully: only those chats are settled.
pub fn needs_settle_context(paused: bool, found: &[Found]) -> bool {
    !paused || found.iter().any(|item| item.chat.is_some() && settles(paused, &item.result))
}

/// Pure: the chats of a sweep whose read is processed, so only they take the read stamp. A read that
/// is not settled (see `settles`) is not stamped as read, so the chat stays eligible for a later tick.
pub fn processed_reads(paused: bool, found: &[Found], read: &[String]) -> Vec<String> {
    read.iter()
        .filter(|chat| found.iter().any(|item| item.chat.as_ref() == Some(*chat) && settles(paused, &item.result)))
        .cloned()
        .collect()
}

#[derive(Debug)]
pub enum Outcome {
    /// The flag is off: nothing was loaded, read or written.
    Off,
    /// The account is in its pause: nothing was listed, read or written. The stored failure is
    /// carried so the pause line can name the reason.
    Paused { until_ms: u64, last_failure: Option<FailureNote> },
    Swept(Sweep),
}

/// Pure: the failure a sweep leaves in the account pace: the first read or listing of the sweep that
/// was rate pressure or a cooldown, with its reason, the sweep time and how many chats failed. None
/// when no read was held back.
pub fn failure_note(found: &[Found], now_ms: u64) -> Option<FailureNote> {
    let pressed: Vec<(&Found, &PassiveError)> = found
        .iter()
        .filter_map(|item| match &item.result {
            Err(error) if matches!(error_reading(error), Reading::Unread | Reading::Pressure | Reading::Cooldown { .. }) => Some((item, error)),
            _ => None,
        })
        .collect();
    let (first, error) = pressed.first()?;
    Some(FailureNote {
        reason: failure_text::reason(error, first.detail.as_deref()),
        at_ms: now_ms,
        chats: pressed.iter().filter(|(item, _)| item.chat.is_some()).count(),
    })
}

/// Pure: the chats of one profile whose stored record holds an open autopilot run. Records that do not
/// decode are not chats of the run and are skipped.
pub fn active_chats(profile: &str, records: &[serde_json::Value]) -> Vec<String> {
    records
        .iter()
        .filter_map(|value| serde_json::from_value::<ChatRecord>(value.clone()).ok())
        .filter(|record| record.profile == profile && record.active.is_some())
        .map(|record| record.chat)
        .collect()
}

/// Pure: the chats of one profile the autopilot still needs: an open run, a queued start or a run
/// state on the record. Their tabs are not closed to make room (see `adapters::browser::tab_pins`).
pub fn protected_chats(profile: &str, records: &[serde_json::Value]) -> Vec<String> {
    records
        .iter()
        .filter_map(|value| serde_json::from_value::<ChatRecord>(value.clone()).ok())
        .filter(|record| record.profile == profile && (record.active.is_some() || !record.queue.is_empty() || record.runtime.run.is_some()))
        .map(|record| record.chat)
        .collect()
}

/// Pure: the pace to store after a sweep. The processed reads are stamped so the same chat is not read
/// again within its chat interval; the account pause is the one `pace::after_sweep` gives the readings.
/// A sweep with pressure stores its failure; otherwise the last stored failure is kept.
fn next_pace(
    pace: Pace, backoff: Backoff, read_started_ms: u64, processed: &[String], keep: &[String], failure: Option<FailureNote>,
) -> Pace {
    let stamped = pace::record_reads(pace, read_started_ms, processed, keep);
    Pace { backoff, last_read_ms: stamped.last_read_ms, last_failed_ms: stamped.last_failed_ms, last_failure: failure.or(stamped.last_failure) }
}

/// Pure: the readings a sweep gives the account pace. An absent tab is not a read, so it neither
/// counts as a success (which would reset the pause schedule) nor as pressure.
pub fn sweep_readings(found: &[Found]) -> Vec<Reading> {
    found.iter().map(|item| reading(&item.result)).filter(|reading| *reading != Reading::Absent).collect()
}

/// Pure: the chats whose read failed on the bridge or the browser. Each takes a penalty stamp, and the
/// account pause is still set by its reading; a listing failure names no chat.
pub fn failed_chats(found: &[Found]) -> Vec<String> {
    found.iter().filter(|item| is_failed_read(&item.result)).filter_map(|item| item.chat.clone()).collect()
}

/// Pure: the stored read times a sweep keeps. A successful listing keeps the chats it named; a failed
/// listing (`None`) names none, so it keeps every stored read time: otherwise the read gap after the
/// last read would be forgotten during the pause.
pub fn retained_read_keys(listed: Option<&[String]>, stored: &BTreeMap<String, u64>) -> Vec<String> {
    match listed {
        Some(listed) => listed.to_vec(),
        None => stored.keys().cloned().collect(),
    }
}

/// Pure: the warning of each read of a sweep, in sweep order.
pub fn found_warnings(profile: &str, found: &[Found]) -> Vec<String> {
    found
        .iter()
        .filter_map(|found| visibility::found_warning(profile, found.chat.as_deref(), &found.result, found.detail.as_deref()))
        .collect()
}

/// Pure: the warnings of a sweep that leaves its account paused. Each chat keeps its own warning,
/// then the pause line names the stored reason of the last failure.
pub fn paused_sweep_warnings(profile: &str, sweep: &Sweep) -> Vec<String> {
    found_warnings(profile, &sweep.found)
        .into_iter()
        .chain(std::iter::once(pace::paused_warning(profile, sweep.backoff.until_ms, sweep.last_failure.as_ref())))
        .collect()
}

/// Edge: one account's sweep. Off writes nothing; a paused account touches nothing; otherwise the
/// account is listed, one chat is read (the stalest allowed one, see `pace::pick_read`) and then the chats of open runs and other stale ones, then the
/// pace is saved when it changed. Ticks run one at a time on `turn` (production: `SWEEP_TURN`). The
/// clock is read after the turn is held, and the read is stamped with the time it starts.
#[allow(clippy::too_many_arguments)]
pub async fn tick<B: PaceStore, C: Fn() -> u64 + Sync>(
    enabled: bool,
    store: &B,
    clock: C,
    turn: &tokio::sync::Mutex<()>,
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    identity: CdpTargetIdentity,
    profile: &str,
    account: &str,
    active: &[String],
) -> io::Result<Outcome> {
    if !enabled {
        return Ok(Outcome::Off);
    }
    let _turn = turn.lock().await;
    // The clock is read once the turn is held: a tick that waited behind another sweep judges the pause
    // and the read gap at the time it may read, not at the time it was called.
    let now_ms = clock();
    let pace = store.load(profile)?;
    if let Gate::Wait { until_ms } = gate(true, &pace, now_ms) {
        return Ok(Outcome::Paused { until_ms, last_failure: pace.last_failure });
    }
    // `listing` is the chats the listing named, or None when the listing failed (see `retained_read_keys`).
    let (found, read, listing, listed, waiting, read_started_ms) = match discovery::discover(mcp, identity, account, &pace, &clock, active).await {
        Ok(Discovery { chats, listed, read, details, waiting, read_started_ms }) => {
            let found: Vec<Found> = chats
                .into_iter()
                .map(|(chat, result)| {
                    let detail = details.get(&chat).cloned();
                    Found { profile: profile.to_owned(), chat: Some(chat), result, detail }
                })
                .collect();
            let count = listed.len();
            (found, read, Some(listed), count, waiting, read_started_ms)
        }
        Err(failure) => {
            let found = vec![Found { profile: profile.to_owned(), chat: None, result: Err(failure.error), detail: Some(failure.detail) }];
            (found, Vec::new(), None, 0, Vec::new(), None)
        }
    };
    let ended_ms = clock();
    let readings = sweep_readings(&found);
    let started_ms = read_started_ms.unwrap_or(ended_ms);
    let keep = retained_read_keys(listing.as_deref(), &pace::attempt_stamps(&pace));
    // The pause and the stamps follow the same paused state: a read the paused account does not settle is not stamped.
    let backoff = pace::after_sweep(&pace, ended_ms, &readings);
    let processed = processed_reads(paused_at(&backoff, ended_ms), &found, &read);
    let next = next_pace(pace.clone(), backoff, started_ms, &processed, &keep, failure_note(&found, ended_ms));
    let next = pace::record_failed(next, ended_ms, &failed_chats(&found), &keep);
    if next != pace {
        store.save(profile, &next)?;
    }
    Ok(Outcome::Swept(Sweep { backoff: next.backoff, found, listed, last_failure: next.last_failure, waiting, at_ms: ended_ms }))
}
#[cfg(test)]
#[path = "cron_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "mixed_sweep_tests.rs"]
mod mixed_sweep_tests;

#[cfg(test)]
#[path = "cron_protected_tests.rs"]
mod protected_tests;
