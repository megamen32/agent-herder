//! Cron discovery tick. Gate and pacing decisions are pure (`pace`); the edge only calls the
//! read-only discovery path, which observes already-open chatgpt.com/c/{id} tabs.
//! It never creates a tab, navigates, or sends its own requests. Each account has its own pace:
//! a pause after read pressure (Transport or RateLimited) and the last read time of each chat.
use super::{
    backoff::Backoff,
    cron_state::PaceStore,
    discovery::{self, Discovery},
    pace::{self, Pace, Reading},
};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive::{ConversationSnapshot, PassiveError};
use crate::application::browser_chat_parent::BrowserMcp;
use std::{io, sync::Arc};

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

/// Pure: what one per-chat result says about the account. Transport and RateLimited are rate
/// pressure; a duplicate tab is not a failure of the read.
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
        PassiveError::RateLimited | PassiveError::Transport => Reading::Pressure,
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
}

#[derive(Debug)]
pub enum Outcome {
    /// The flag is off: nothing was loaded, read or written.
    Off,
    /// The account is in its pause: nothing was listed, read or written.
    Paused { until_ms: u64 },
    Swept(Sweep),
}

/// Pure: the pace to store after a sweep. The attempted reads are stamped so the same chat is not
/// read again within a minute; the account pause follows the readings (see `pace::after_sweep`).
fn next_pace(pace: Pace, now_ms: u64, readings: &[Reading], read: &[String], listed: &[String]) -> Pace {
    let backoff = pace::after_sweep(&pace, now_ms, readings, None);
    let stamped = pace::record_reads(pace, now_ms, read, listed);
    Pace { backoff, last_read_ms: stamped.last_read_ms }
}

/// Edge: one account's sweep. Off writes nothing; a paused account touches nothing; otherwise the
/// account is listed and its chats are read as far as their own minute allows, then the pace is saved
/// when it changed.
pub async fn tick<B: PaceStore>(
    enabled: bool,
    store: &B,
    now_ms: u64,
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    identity: CdpTargetIdentity,
    profile: &str,
    account: &str,
) -> io::Result<Outcome> {
    if !enabled {
        return Ok(Outcome::Off);
    }
    let pace = store.load(profile)?;
    if let Gate::Wait { until_ms } = gate(true, &pace, now_ms) {
        return Ok(Outcome::Paused { until_ms });
    }
    let (next, sweep) = match discovery::discover(mcp, identity, account, &pace, now_ms).await {
        Ok(Discovery { chats, listed, read, details }) => {
            let found: Vec<Found> = chats
                .into_iter()
                .map(|(chat, result)| {
                    let detail = details.get(&chat).cloned();
                    Found { profile: profile.to_owned(), chat: Some(chat), result, detail }
                })
                .collect();
            let readings: Vec<Reading> = found.iter().map(|item| reading(&item.result)).collect();
            let next = next_pace(pace.clone(), now_ms, &readings, &read, &listed);
            (next, (found, listed.len()))
        }
        Err(failure) => {
            let readings = [error_reading(&failure.error)];
            let next = next_pace(pace.clone(), now_ms, &readings, &[], &[]);
            let found = vec![Found { profile: profile.to_owned(), chat: None, result: Err(failure.error), detail: Some(failure.detail) }];
            (next, (found, 0))
        }
    };
    if next != pace {
        store.save(profile, &next)?;
    }
    let (found, listed) = sweep;
    Ok(Outcome::Swept(Sweep { backoff: next.backoff, found, listed }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::backoff::Backoff;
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
        block(tick(true, store, now_ms, bridge.clone(), identity(), profile, "acct")).unwrap()
    }

    fn paused_until(outcome: &Outcome) -> Option<u64> {
        match outcome {
            Outcome::Paused { until_ms } => Some(*until_ms),
            _ => None,
        }
    }

    #[test]
    fn autopilot_cron_flag_off_neither_reads_nor_writes() {
        let store = Store::holding("maha", Pace { backoff: Backoff { failures: 4, until_ms: 9 }, last_read_ms: BTreeMap::new() });
        let bridge = Bridge::with_chats(&["a"]);
        let outcome = block(tick(false, &store, 0, bridge.clone(), identity(), "maha", "acct")).unwrap();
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
        // Each sweep runs exactly when the previous pause ends: 1, 2, 4, 8, 16, then the 30-minute cap.
        for now in [0, 60_000, 180_000, 420_000, 900_000, 1_860_000, 3_660_000] {
            match sweep_at(&store, &bridge, now, "maha") {
                Outcome::Swept(sweep) => until.push(sweep.backoff.until_ms),
                other => panic!("sweep at {now} must run: {other:?}"),
            }
        }
        assert_eq!(until, vec![60_000, 180_000, 420_000, 900_000, 1_860_000, 3_660_000, 5_460_000]);
    }

    #[test]
    fn autopilot_cron_two_accounts_pause_independently() {
        let store = Store::holding("a", Pace { backoff: Backoff { failures: 1, until_ms: 1_000_000 }, last_read_ms: BTreeMap::new() });
        let bridge = Bridge::with_chats(&["x"]);
        assert_eq!(paused_until(&sweep_at(&store, &bridge, 0, "a")), Some(1_000_000));
        assert_eq!(bridge.calls().len(), 0, "the paused account made no browser call");
        let other = sweep_at(&store, &bridge, 0, "b");
        assert!(matches!(other, Outcome::Swept(_)), "{other:?}");
        assert!(bridge.chat_reads() > 0, "the other account reads");
        assert_eq!(store.paces.borrow()["a"].backoff, Backoff { failures: 1, until_ms: 1_000_000 });
    }

    #[test]
    fn autopilot_cron_per_chat_minimum_interval_skips_a_chat_read_within_sixty_seconds() {
        let recent = BTreeMap::from([("a".to_owned(), 50_000), ("b".to_owned(), 50_000)]);
        let store = Store::holding("maha", Pace { backoff: Backoff::default(), last_read_ms: recent });
        let bridge = Bridge::with_chats(&["a", "b"]);
        let throttled = sweep_at(&store, &bridge, 60_000, "maha");
        assert!(matches!(throttled, Outcome::Swept(_)), "{throttled:?}");
        assert_eq!(bridge.calls(), vec!["browser_tabs".to_owned()], "only the listing; no chat was read");
        let later = sweep_at(&store, &bridge, 110_000, "maha");
        assert!(matches!(later, Outcome::Swept(_)), "{later:?}");
        assert!(bridge.chat_reads() > 0, "after 60 s the chats are read again");
    }

    #[test]
    fn autopilot_cron_reading_table() {
        let snapshot = ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None };
        let cases: [(Result<Option<ConversationSnapshot>, PassiveError>, Reading); 7] = [
            (Ok(Some(snapshot)), Reading::Read),
            (Ok(None), Reading::Absent),
            (Err(PassiveError::RateLimited), Reading::Pressure),
            (Err(PassiveError::Transport), Reading::Pressure),
            (Err(PassiveError::Duplicate), Reading::Neutral),
            (Err(PassiveError::AccountChanged), Reading::Failed),
            (Err(PassiveError::Duplicate), Reading::Neutral),
        ];
        for (result, expected) in cases {
            assert_eq!(reading(&result), expected, "{result:?}");
        }
    }
}
