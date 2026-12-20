//! Cron discovery tick. Gate and pacing decisions are pure (`pace`); the edge only calls the
//! read-only discovery path, which observes already-open chatgpt.com/c/{id} tabs.
//! It never creates a tab, navigates, or sends its own requests. Each account has its own pace:
//! a pause after read pressure (Transport) or a cooldown that names its retry, and the last read time of each chat.
use super::{
    ChatRecord,
    backoff::Backoff,
    cron_state::PaceStore,
    discovery::{self, Discovery},
    failure_text,
    pace::{self, FailureNote, Pace, Reading},
    visibility,
};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive::{ConversationSnapshot, PassiveError};
use crate::application::browser_chat_parent::BrowserMcp;
use std::{io, sync::Arc};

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

/// Pure: what one per-chat result says about the account. Transport is rate pressure; a cooldown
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
        PassiveError::RateLimited(None) | PassiveError::Transport => Reading::Pressure,
        PassiveError::Duplicate => Reading::Neutral,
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
            Err(error) if matches!(error_reading(error), Reading::Pressure | Reading::Cooldown { .. }) => Some((item, error)),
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

/// Pure: the pace to store after a sweep. The attempted reads are stamped so the same chat is not
/// read again within its chat interval; the account pause follows the readings (see `pace::after_sweep`).
/// A sweep with pressure stores its failure; otherwise the last stored failure is kept.
fn next_pace(
    pace: Pace, now_ms: u64, readings: &[Reading], read: &[String], read_started_ms: u64, listed: &[String], failure: Option<FailureNote>,
) -> Pace {
    let backoff = pace::after_sweep(&pace, now_ms, readings);
    let stamped = pace::record_reads(pace, read_started_ms, read, listed);
    Pace { backoff, last_read_ms: stamped.last_read_ms, last_failure: failure.or(stamped.last_failure) }
}

/// Pure: the warnings of a sweep that leaves its account paused. Each chat keeps its own warning,
/// then the pause line names the stored reason of the last failure.
pub fn paused_sweep_warnings(profile: &str, sweep: &Sweep) -> Vec<String> {
    sweep
        .found
        .iter()
        .filter_map(|found| visibility::found_warning(profile, found.chat.as_deref(), &found.result, found.detail.as_deref()))
        .chain(std::iter::once(pace::paused_warning(profile, sweep.backoff.until_ms, sweep.last_failure.as_ref())))
        .collect()
}

/// Edge: one account's sweep. Off writes nothing; a paused account touches nothing; otherwise the
/// account is listed, at most one chat is read (the stalest allowed one, see `pace::pick_read`), then the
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
    let (found, read, named, waiting, read_started_ms) = match discovery::discover(mcp, identity, account, &pace, &clock, active).await {
        Ok(Discovery { chats, listed, read, details, waiting, read_started_ms }) => {
            let found: Vec<Found> = chats
                .into_iter()
                .map(|(chat, result)| {
                    let detail = details.get(&chat).cloned();
                    Found { profile: profile.to_owned(), chat: Some(chat), result, detail }
                })
                .collect();
            (found, read, listed, waiting, read_started_ms)
        }
        Err(failure) => {
            let found = vec![Found { profile: profile.to_owned(), chat: None, result: Err(failure.error), detail: Some(failure.detail) }];
            (found, Vec::new(), Vec::new(), Vec::new(), None)
        }
    };
    let ended_ms = clock();
    let readings: Vec<Reading> = found.iter().map(|item| reading(&item.result)).collect();
    let started_ms = read_started_ms.unwrap_or(ended_ms);
    let next = next_pace(pace.clone(), ended_ms, &readings, &read, started_ms, &named, failure_note(&found, ended_ms));
    if next != pace {
        store.save(profile, &next)?;
    }
    Ok(Outcome::Swept(Sweep { backoff: next.backoff, found, listed: named.len(), last_failure: next.last_failure, waiting }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::backoff::Backoff;
    use crate::workflows::autopilot::pace::cooldown_jitter;
    use serde_json::{Value, json};
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    /// Fake per-account store: loads and saves are counted, each profile holds its own pace.
    #[derive(Default)]
    struct Store {
        paces: RefCell<BTreeMap<String, Pace>>,
        loads: Cell<usize>,
        saves: RefCell<Vec<(String, Pace)>>,
    }

    impl Store {
        fn holding(profile: &str, pace: Pace) -> Self {
            let store = Self::default();
            store.paces.borrow_mut().insert(profile.to_owned(), pace);
            store
        }
    }

    impl PaceStore for Store {
        fn load(&self, profile: &str) -> io::Result<Pace> {
            self.loads.set(self.loads.get() + 1);
            Ok(self.paces.borrow().get(profile).cloned().unwrap_or_default())
        }
        fn save(&self, profile: &str, pace: &Pace) -> io::Result<()> {
            self.saves.borrow_mut().push((profile.to_owned(), pace.clone()));
            self.paces.borrow_mut().insert(profile.to_owned(), pace.clone());
            Ok(())
        }
    }

    /// Fake bezbrowser: the listing answers the given tabs; every other tool is refused with a
    /// bridge error, which the chat read maps to Transport. Every call is recorded.
    struct Bridge {
        tabs: Vec<&'static str>,
        calls: Mutex<Vec<String>>,
    }

    impl Bridge {
        fn with_chats(chats: &[&'static str]) -> Arc<Self> {
            Arc::new(Self { tabs: chats.to_vec(), calls: Mutex::new(Vec::new()) })
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
        fn chat_reads(&self) -> usize {
            self.calls().iter().filter(|tool| tool.as_str() != "browser_tabs").count()
        }
    }

    impl BrowserMcp for Bridge {
        fn call(&self, tool: &str, _: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
            self.calls.lock().unwrap().push(tool.to_owned());
            if tool == "browser_tabs" {
                let tabs: Vec<Value> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(index, chat)| json!({"tabId": index + 1, "url": format!("https://chatgpt.com/c/{chat}")}))
                    .collect();
                return Ok(json!({"tabs": tabs}));
            }
            Err(crate::application::completion::ParentSinkError::unknown("browser_chat_tool_error"))
        }
    }

    fn identity() -> CdpTargetIdentity {
        CdpTargetIdentity {
            node_id: "n".into(),
            instance_id: "i".into(),
            browser_context_id: "c".into(),
            target_id: "t".into(),
        }
    }

    fn block<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(future)
    }

    fn sweep_at(store: &Store, bridge: &Arc<Bridge>, now_ms: u64, profile: &str) -> Outcome {
        block(tick(true, store, move || now_ms, &tokio::sync::Mutex::new(()), bridge.clone(), identity(), profile, "acct", &[])).unwrap()
    }

    fn paused_until(outcome: &Outcome) -> Option<u64> {
        match outcome {
            Outcome::Paused { until_ms, .. } => Some(*until_ms),
            _ => None,
        }
    }

    fn found_item(chat: Option<&str>, result: Result<Option<ConversationSnapshot>, PassiveError>, detail: Option<&str>) -> Found {
        Found { profile: "maha".into(), chat: chat.map(str::to_owned), result, detail: detail.map(str::to_owned) }
    }

    #[test]
    fn autopilot_cron_failure_note_table() {
        let snapshot = || ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None };
        let note = |reason: &str, chats: usize| Some(FailureNote { reason: reason.into(), at_ms: 500, chats });
        let cases: Vec<(Vec<Found>, Option<FailureNote>)> = vec![
            (vec![], None),
            (vec![found_item(Some("a"), Ok(Some(snapshot())), None)], None),
            (vec![found_item(Some("a"), Ok(None), None), found_item(Some("b"), Err(PassiveError::Duplicate), None)], None),
            (vec![found_item(Some("a"), Err(PassiveError::AccountChanged), None)], None),
            (
                vec![found_item(Some("a"), Err(PassiveError::Transport), Some("read timed out after 60 s"))],
                note("Transport: read timed out after 60 s", 1),
            ),
            (
                vec![
                    found_item(Some("a"), Ok(Some(snapshot())), None),
                    found_item(Some("b"), Err(PassiveError::RateLimited(None)), None),
                    found_item(Some("c"), Err(PassiveError::Transport), None),
                ],
                note("RateLimited", 2),
            ),
            (
                vec![found_item(None, Err(PassiveError::RateLimited(Some(240_000))), Some("browser_chat_tool_error: owner_read_cooling_down"))],
                note("cooldown, retry after 240 s: browser_chat_tool_error: owner_read_cooling_down", 0),
            ),
            (vec![found_item(None, Err(PassiveError::Transport), Some("browser_chat_unreachable"))], note("Transport: browser_chat_unreachable", 0)),
        ];
        for (found, expected) in cases {
            assert_eq!(failure_note(&found, 500), expected, "found={found:?}");
        }
    }

    #[test]
    fn autopilot_cron_failing_sweep_keeps_the_chat_warning_and_names_the_pause_with_its_reason() {
        let store = Store::default();
        let bridge = Bridge::with_chats(&["a"]);
        let Outcome::Swept(sweep) = sweep_at(&store, &bridge, 0, "maha") else { panic!("the failing sweep runs") };
        assert_eq!(
            paused_sweep_warnings("maha", &sweep),
            vec![
                "chat a: read failed (Transport); not settled, retried on the next sweep".to_owned(),
                "autopilot account maha: paused until 1970-01-01T00:01:00+00:00 after read failures (last: Transport at 1970-01-01T00:00:00+00:00); no reads"
                    .to_owned(),
            ]
        );
        assert_eq!(
            store.paces.borrow()["maha"].last_failure,
            Some(FailureNote { reason: "Transport".into(), at_ms: 0, chats: 1 }),
            "the reason is stored in the account pace"
        );
    }

    #[test]
    fn autopilot_cron_next_paused_sweep_warning_still_names_the_stored_reason() {
        let store = Store::default();
        let bridge = Bridge::with_chats(&["a"]);
        sweep_at(&store, &bridge, 0, "maha");
        let Outcome::Paused { until_ms, last_failure } = sweep_at(&store, &bridge, 30_000, "maha") else { panic!("the account is paused") };
        assert_eq!(
            pace::paused_warning("maha", until_ms, last_failure.as_ref()),
            "autopilot account maha: paused until 1970-01-01T00:01:00+00:00 after read failures (last: Transport at 1970-01-01T00:00:00+00:00); no reads"
        );
    }

    #[test]
    fn autopilot_cron_flag_off_neither_reads_nor_writes() {
        let store = Store::holding("maha", Pace { backoff: Backoff { failures: 4, until_ms: 9 }, ..Pace::default() });
        let bridge = Bridge::with_chats(&["a"]);
        let outcome = block(tick(false, &store, || 0, &tokio::sync::Mutex::new(()), bridge.clone(), identity(), "maha", "acct", &[])).unwrap();
        assert!(matches!(outcome, Outcome::Off));
        assert_eq!(store.loads.get(), 0);
        assert!(store.saves.borrow().is_empty());
        assert!(bridge.calls().is_empty());
    }

    #[test]
    fn autopilot_cron_transport_pauses_the_account_and_the_paused_sweep_makes_no_calls() {
        let store = Store::default();
        let bridge = Bridge::with_chats(&["a", "b"]);
        let first = sweep_at(&store, &bridge, 0, "maha");
        assert!(matches!(first, Outcome::Swept(_)), "{first:?}");
        assert!(bridge.chat_reads() > 0, "the first sweep reads the chats");
        assert_eq!(store.paces.borrow()["maha"].backoff, Backoff { failures: 1, until_ms: 60_000 });
        let calls_after_first = bridge.calls().len();

        let second = sweep_at(&store, &bridge, 30_000, "maha");
        assert_eq!(paused_until(&second), Some(60_000));
        assert_eq!(bridge.calls().len(), calls_after_first, "a paused account touches the browser zero times");
    }

    #[test]
    fn autopilot_cron_the_pause_ends_and_the_account_reads_again() {
        let store = Store::default();
        let bridge = Bridge::with_chats(&["a"]);
        sweep_at(&store, &bridge, 0, "maha");
        let before = bridge.calls().len();
        let third = sweep_at(&store, &bridge, 60_000, "maha");
        assert!(matches!(third, Outcome::Swept(_)), "{third:?}");
        assert!(bridge.calls().len() > before, "after the window the chats are read again");
    }

    #[test]
    fn autopilot_cron_repeated_transport_failures_double_the_pause_up_to_the_cap() {
        let store = Store::default();
        let bridge = Bridge::with_chats(&["a"]);
        let mut until = Vec::new();
        // Each sweep runs when the previous pause ends, or when the chat may be read again (five minutes
        // after its last read): the pauses are 1, 2, 4, 8, 16, then the 30-minute cap.
        for now in [0, 300_000, 600_000, 900_000, 1_380_000, 2_340_000, 4_140_000] {
            match sweep_at(&store, &bridge, now, "maha") {
                Outcome::Swept(sweep) => until.push(sweep.backoff.until_ms),
                other => panic!("sweep at {now} must run: {other:?}"),
            }
        }
        assert_eq!(until, vec![60_000, 420_000, 840_000, 1_380_000, 2_340_000, 4_140_000, 5_940_000]);
    }

    #[test]
    fn autopilot_cron_two_accounts_pause_independently() {
        let store = Store::holding("a", Pace { backoff: Backoff { failures: 1, until_ms: 1_000_000 }, ..Pace::default() });
        let bridge = Bridge::with_chats(&["x"]);
        assert_eq!(paused_until(&sweep_at(&store, &bridge, 0, "a")), Some(1_000_000));
        assert_eq!(bridge.calls().len(), 0, "the paused account made no browser call");
        let other = sweep_at(&store, &bridge, 0, "b");
        assert!(matches!(other, Outcome::Swept(_)), "{other:?}");
        assert!(bridge.chat_reads() > 0, "the other account reads");
        assert_eq!(store.paces.borrow()["a"].backoff, Backoff { failures: 1, until_ms: 1_000_000 });
    }

    #[test]
    fn autopilot_cron_per_chat_minimum_interval_skips_a_chat_read_within_five_minutes() {
        let recent = BTreeMap::from([("a".to_owned(), 50_000), ("b".to_owned(), 50_000)]);
        let store = Store::holding("maha", Pace { last_read_ms: recent, ..Pace::default() });
        let bridge = Bridge::with_chats(&["a", "b"]);
        let throttled = sweep_at(&store, &bridge, 60_000, "maha");
        assert!(matches!(throttled, Outcome::Swept(_)), "{throttled:?}");
        assert_eq!(bridge.calls(), vec!["browser_tabs".to_owned()], "only the listing; no chat was read");
        let later = sweep_at(&store, &bridge, 350_000, "maha");
        assert!(matches!(later, Outcome::Swept(_)), "{later:?}");
        assert!(bridge.chat_reads() > 0, "after five minutes the chats are read again");
    }

    #[test]
    fn autopilot_cron_reading_table() {
        let snapshot = ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None };
        let cases: [(Result<Option<ConversationSnapshot>, PassiveError>, Reading); 8] = [
            (Ok(Some(snapshot)), Reading::Read),
            (Ok(None), Reading::Absent),
            (Err(PassiveError::RateLimited(None)), Reading::Pressure),
            (Err(PassiveError::RateLimited(Some(240_000))), Reading::Cooldown { retry_after_ms: 240_000 }),
            (Err(PassiveError::Transport), Reading::Pressure),
            (Err(PassiveError::Duplicate), Reading::Neutral),
            (Err(PassiveError::AccountChanged), Reading::Failed),
            (Err(PassiveError::Duplicate), Reading::Neutral),
        ];
        for (result, expected) in cases {
            assert_eq!(reading(&result), expected, "{result:?}");
        }
    }

    #[test]
    fn autopilot_cron_active_chats_table() {
        use crate::workflows::autopilot::{Active, Start};
        let start = Start { command_id: "cmd".into(), manual_key: "key".into(), hint: None, preceding: Vec::new(), previous_answer: None, blocked_reason: None };
        let idle = |profile: &str, chat: &str| serde_json::to_value(ChatRecord::new(profile, chat)).unwrap();
        let running = |profile: &str, chat: &str| {
            let mut record = ChatRecord::new(profile, chat);
            record.active = Some(Active { start: start.clone(), off_requested: false, run_id: None });
            serde_json::to_value(record).unwrap()
        };
        let cases: Vec<(&str, Vec<Value>, Vec<&str>)> = vec![
            ("maha", vec![], vec![]),
            ("maha", vec![idle("maha", "a"), running("maha", "b")], vec!["b"]),
            ("maha", vec![running("other", "c")], vec![]),
            ("maha", vec![json!("not a chat record"), running("maha", "d")], vec!["d"]),
        ];
        for (profile, records, expected) in cases {
            let expected: Vec<String> = expected.into_iter().map(str::to_owned).collect();
            assert_eq!(active_chats(profile, &records), expected, "{profile} {records:?}");
        }
    }

    /// Fake bezbrowser whose owner refuses every call with its cooldown: `owner_read_cooling_down`
    /// and the `retry_after_ms` the owner names, as the bridge returns them.
    struct Cooling {
        retry_after_ms: u64,
    }

    impl BrowserMcp for Cooling {
        fn call(&self, _: &str, _: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
            Err(crate::application::completion::ParentSinkError {
                code: "browser_chat_tool_error",
                retry_at: None,
                retry_after_ms: Some(self.retry_after_ms),
                message: "owner_read_cooling_down".into(),
            })
        }
    }

    fn cooling_sweep_at(store: &Store, cooler: &Arc<Cooling>, now_ms: u64) -> Outcome {
        block(tick(true, store, move || now_ms, &tokio::sync::Mutex::new(()), cooler.clone(), identity(), "maha", "acct", &[])).unwrap()
    }

    #[test]
    fn autopilot_cron_owner_cooldown_pauses_for_its_retry_and_counts_no_failure() {
        let store = Store::default();
        let cooler = Arc::new(Cooling { retry_after_ms: 240_000 });
        let Outcome::Swept(sweep) = cooling_sweep_at(&store, &cooler, 0) else { panic!("the cooldown sweep runs") };
        let jitter = cooldown_jitter(0, 240_000);
        assert_eq!(sweep.backoff, Backoff { failures: 0, until_ms: 240_000 + jitter });
        assert_eq!(store.paces.borrow()["maha"].backoff, Backoff { failures: 0, until_ms: 240_000 + jitter });
        let warnings = paused_sweep_warnings("maha", &sweep);
        assert_eq!(
            warnings[0],
            "autopilot account maha: chat listing not read, retry after 240 s (cooldown); no chat was read",
            "the cooldown is named, not a read failure"
        );
        let stored = store.paces.borrow()["maha"].last_failure.clone().expect("the cooldown is the stored reason");
        assert!(stored.reason.starts_with("cooldown, retry after 240 s"), "{stored:?}");
    }

    #[test]
    fn autopilot_cron_owner_cooldown_repeated_after_each_pause_never_grows_the_counter() {
        let store = Store::default();
        let cooler = Arc::new(Cooling { retry_after_ms: 240_000 });
        let mut now = 0;
        for _ in 0..4 {
            let Outcome::Swept(sweep) = cooling_sweep_at(&store, &cooler, now) else { panic!("the sweep at {now} runs") };
            assert_eq!(sweep.backoff.failures, 0, "a cooldown is not a failure");
            let pause = sweep.backoff.until_ms - now;
            assert!((240_000..=240_000 + cooldown_jitter(now, 240_000)).contains(&pause), "pause {pause} at {now}");
            now = sweep.backoff.until_ms;
        }
    }

    /// Fake bezbrowser: the listing names one open chat, but the owner refuses the chat's own claim
    /// with its cooldown and the retry it names, as the per-chat read sees it.
    struct ChatCooling {
        retry_after_ms: u64,
    }

    impl BrowserMcp for ChatCooling {
        fn call(&self, tool: &str, _: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
            if tool == "browser_tabs" {
                return Ok(json!({"tabs": [{"tabId": 1, "url": "https://chatgpt.com/c/a"}]}));
            }
            Err(crate::application::completion::ParentSinkError {
                code: "browser_chat_tool_error",
                retry_at: None,
                retry_after_ms: Some(self.retry_after_ms),
                message: "owner_read_cooling_down".into(),
            })
        }
    }

    #[test]
    fn autopilot_cron_chat_read_cooldown_pauses_for_its_retry_and_counts_no_failure() {
        let store = Store::default();
        let chat_cooler = Arc::new(ChatCooling { retry_after_ms: 240_000 });
        let Outcome::Swept(sweep) = block(tick(true, &store, || 0, &tokio::sync::Mutex::new(()), chat_cooler, identity(), "maha", "acct", &[])).unwrap() else {
            panic!("the sweep runs")
        };
        let jitter = cooldown_jitter(0, 240_000);
        assert_eq!(sweep.backoff, Backoff { failures: 0, until_ms: 240_000 + jitter });
        assert_eq!(store.paces.borrow()["maha"].backoff, Backoff { failures: 0, until_ms: 240_000 + jitter });
        let [chat] = sweep.found.as_slice() else { panic!("one chat was read: {:?}", sweep.found) };
        assert_eq!(chat.chat.as_deref(), Some("a"));
        assert!(
            matches!(chat.result, Err(PassiveError::RateLimited(Some(240_000)))),
            "the chat is refused for the cooldown, not failed: {:?}",
            chat.result
        );
    }

    #[test]
    fn autopilot_cron_owner_cooldown_without_retry_keeps_the_exponential_rule() {
        struct Unknown;
        impl BrowserMcp for Unknown {
            fn call(&self, _: &str, _: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
                Err(crate::application::completion::ParentSinkError::unknown("browser_chat_tool_error"))
            }
        }
        let store = Store::default();
        let Outcome::Swept(first) = block(tick(true, &store, || 0, &tokio::sync::Mutex::new(()), Arc::new(Unknown), identity(), "maha", "acct", &[])).unwrap() else { panic!("runs") };
        assert_eq!(first.backoff, Backoff { failures: 1, until_ms: 60_000 });
    }
}
