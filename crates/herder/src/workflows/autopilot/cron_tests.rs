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
            "chat a: read failed (Transport: browser_tab_claim: browser_chat_tool_error); not settled, retried on the next sweep".to_owned(),
            "autopilot account maha: paused until 1970-01-01T00:01:00+00:00 after read failures (last: Transport: browser_tab_claim: browser_chat_tool_error at 1970-01-01T00:00:00+00:00); no reads"
                .to_owned(),
        ]
    );
    assert_eq!(
        store.paces.borrow()["maha"].last_failure,
        Some(FailureNote { reason: "Transport: browser_tab_claim: browser_chat_tool_error".into(), at_ms: 0, chats: 1 }),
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
        "autopilot account maha: paused until 1970-01-01T00:01:00+00:00 after read failures (last: Transport: browser_tab_claim: browser_chat_tool_error at 1970-01-01T00:00:00+00:00); no reads"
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
fn autopilot_cron_a_long_bridge_outage_leaves_the_account_paused_for_minutes_not_half_an_hour() {
    let store = Store::default();
    let bridge = Bridge::with_chats(&["a"]);
    let mut until = Vec::new();
    // Each sweep runs when the previous pause ends, or when the chat may be read again (five minutes
    // after its last read): the first pause is 1 minute, then 2 however long the bridge is out.
    for now in [0, 300_000, 600_000, 900_000, 1_200_000, 1_500_000, 1_800_000] {
        match sweep_at(&store, &bridge, now, "maha") {
            Outcome::Swept(sweep) => until.push(sweep.backoff.until_ms),
            other => panic!("sweep at {now} must run: {other:?}"),
        }
    }
    assert_eq!(until, vec![60_000, 420_000, 720_000, 1_020_000, 1_320_000, 1_620_000, 1_920_000]);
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

/// Fake bezbrowser whose account listing is down: every call fails with a bridge error.
struct ListingDown;

impl BrowserMcp for ListingDown {
    fn call(&self, tool: &str, _: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
        assert_eq!(tool, "browser_tabs", "a failed listing reads no chat");
        Err(crate::application::completion::ParentSinkError::unknown("browser_bridge_down"))
    }
}

#[test]
fn autopilot_cron_listing_failure_keeps_the_read_gap_of_the_last_read() {
    // Chat a was read at 0 s: its stored read time is the account's last read.
    let store = Store::holding("maha", Pace { last_read_ms: BTreeMap::from([("a".to_owned(), 0)]), ..Pace::default() });
    let listing_down = Arc::new(ListingDown);
    // The listing fails at 10 s: the account pauses for its retry, and the read times must survive it.
    let _ = block(tick(true, &store, || 10_000, &tokio::sync::Mutex::new(()), listing_down, identity(), "maha", "acct", &[])).unwrap();
    assert_eq!(store.paces.borrow()["maha"].last_read_ms.get("a"), Some(&0), "the failed listing keeps the stored read time");
    let later = Bridge::with_chats(&["a"]);
    let _ = sweep_at(&store, &later, 70_000, "maha");
    assert_eq!(later.chat_reads(), 0, "the 120 s gap after the read at 0 s still holds at 70 s");
}

#[test]
fn autopilot_cron_pause_is_judged_at_the_sweep_clock_table() {
    let sweep = |until_ms: u64, at_ms: u64| Sweep {
        backoff: Backoff { failures: 1, until_ms },
        found: Vec::new(),
        listed: 0,
        last_failure: None,
        waiting: Vec::new(),
        at_ms,
    };
    // (sweep, expected paused)
    let cases: Vec<(Sweep, bool)> = vec![(sweep(0, 0), false), (sweep(2_000, 1_000), true), (sweep(2_000, 2_000), false), (sweep(2_000, 3_000), false)];
    for (case, expected) in cases {
        assert_eq!(paused_after_sweep(&case), expected, "{case:?}");
    }
}

#[test]
fn autopilot_cron_sweep_is_stamped_with_the_last_clock_read_of_the_tick() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let store = Store::default();
    let bridge = Bridge::with_chats(&["a"]);
    let calls = AtomicU64::new(0);
    // Each clock read returns the next second: the gate, the read start and the sweep end.
    let clock = || calls.fetch_add(1, Ordering::SeqCst) * 1_000;
    let Outcome::Swept(sweep) = block(tick(true, &store, clock, &tokio::sync::Mutex::new(()), bridge.clone(), identity(), "maha", "acct", &[])).unwrap() else {
        panic!("the sweep runs")
    };
    let last_read = (calls.load(Ordering::SeqCst) - 1) * 1_000;
    assert_eq!(sweep.at_ms, last_read, "the pause is judged at the clock read after the turn");
}

#[test]
fn autopilot_cron_reading_table() {
    let snapshot = ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None };
    let cases: [(Result<Option<ConversationSnapshot>, PassiveError>, Reading); 9] = [
        (Ok(Some(snapshot)), Reading::Read),
        (Ok(None), Reading::Absent),
        (Err(PassiveError::RateLimited(None)), Reading::Pressure),
        (Err(PassiveError::RateLimited(Some(240_000))), Reading::Cooldown { retry_after_ms: 240_000 }),
        (Err(PassiveError::Transport), Reading::Unread),
        (Err(PassiveError::Duplicate), Reading::Neutral),
        (Err(PassiveError::AccountChanged), Reading::Failed),
        (Err(PassiveError::NoData), Reading::Neutral),
        (Err(PassiveError::Duplicate), Reading::Neutral),
    ];
    for (result, expected) in cases {
        assert_eq!(reading(&result), expected, "{result:?}");
    }
}

#[test]
fn autopilot_cron_sweep_readings_table() {
    let snapshot = || ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None };
    let cases: Vec<(Vec<Found>, Vec<Reading>)> = vec![
        (vec![], vec![]),
        (vec![found_item(Some("a"), Ok(None), None)], vec![]),
        (vec![found_item(Some("a"), Ok(None), None), found_item(Some("b"), Ok(Some(snapshot())), None)], vec![Reading::Read]),
        (vec![found_item(Some("a"), Ok(None), None), found_item(Some("b"), Err(PassiveError::AccountChanged), None)], vec![Reading::Failed]),
        (vec![found_item(Some("a"), Err(PassiveError::Transport), None), found_item(Some("b"), Ok(None), None)], vec![Reading::Unread]),
    ];
    for (found, expected) in cases {
        assert_eq!(sweep_readings(&found), expected, "found={found:?}");
    }
}

#[test]
fn autopilot_cron_failed_chats_table() {
    let snapshot = || ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None };
    let cases: Vec<(Vec<Found>, Vec<&str>)> = vec![
        (vec![], vec![]),
        (vec![found_item(Some("a"), Ok(Some(snapshot())), None)], vec![]),
        (vec![found_item(Some("a"), Ok(None), None)], vec![]),
        (vec![found_item(Some("a"), Err(PassiveError::Transport), Some("read timed out"))], vec!["a"]),
        (vec![found_item(Some("a"), Err(PassiveError::AccountChanged), None), found_item(Some("b"), Err(PassiveError::Transport), None)], vec!["b"]),
        (vec![found_item(None, Err(PassiveError::Transport), Some("browser_chat_unreachable"))], vec![]),
        (vec![found_item(Some("a"), Err(PassiveError::RateLimited(Some(240_000))), None)], vec![]),
    ];
    for (found, expected) in cases {
        assert_eq!(failed_chats(&found), expected.into_iter().map(str::to_owned).collect::<Vec<_>>(), "found={found:?}");
    }
}

#[test]
fn autopilot_cron_active_chats_table() {
    use crate::workflows::autopilot::{Active, Start};
    let start = Start { command_id: "cmd".into(), manual_key: "key".into(), hint: None, goal: None, preceding: Vec::new(), previous_answer: None, blocked_reason: None, moves: 0 };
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

#[test]
fn autopilot_cron_retained_read_keys_table() {
    let stored = BTreeMap::from([("a".to_owned(), 1_u64), ("b".to_owned(), 2_u64)]);
    let cases: Vec<(Option<Vec<String>>, Vec<&str>, &str)> = vec![
        (
            Some(vec!["a".to_owned(), "c".to_owned()]),
            vec!["a", "c"],
            "successful listing keeps the listed chats only",
        ),
        (Some(Vec::new()), Vec::new(), "successful empty listing keeps no read time"),
        (None, vec!["a", "b"], "failed listing keeps every stored read time"),
    ];
    for (listing, expected, why) in cases {
        let expected: Vec<String> = expected.into_iter().map(str::to_owned).collect();
        assert_eq!(retained_read_keys(listing.as_deref(), &stored), expected, "{why}");
    }
    assert_eq!(retained_read_keys(None, &BTreeMap::new()), Vec::<String>::new(), "no stored times, nothing kept");
}

/// Fake bezbrowser with one open tab per chat. A chat in `mounted` holds its page: its read reaches
/// the account check, which this fake refuses (`AccountChanged`: an attempted read, not pressure). Any
/// other chat has an open tab that no longer holds it: its read is `Absent`. Claims are recorded in order.
struct Mounting {
    tabs: Vec<&'static str>,
    mounted: Mutex<Vec<&'static str>>,
    claimed: Mutex<String>,
    claims: Mutex<Vec<String>>,
}

impl Mounting {
    fn new(tabs: &[&'static str]) -> Arc<Self> {
        Arc::new(Self { tabs: tabs.to_vec(), mounted: Mutex::new(Vec::new()), claimed: Mutex::new(String::new()), claims: Mutex::new(Vec::new()) })
    }
    fn mount(&self, chat: &'static str) {
        self.mounted.lock().unwrap().push(chat);
    }
    fn claims(&self) -> Vec<String> {
        self.claims.lock().unwrap().clone()
    }
}

impl BrowserMcp for Mounting {
    fn call(&self, tool: &str, args: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
        match tool {
            "browser_tabs" => {
                let tabs: Vec<Value> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(index, chat)| json!({"tabId": index + 1, "url": format!("https://chatgpt.com/c/{chat}")}))
                    .collect();
                Ok(json!({"tabs": tabs}))
            }
            "browser_tab_claim" => {
                let tab = usize::try_from(args["tabId"].as_u64().unwrap_or(0)).unwrap_or(0);
                let chat = self.tabs[tab - 1].to_owned();
                self.claims.lock().unwrap().push(chat.clone());
                *self.claimed.lock().unwrap() = chat;
                Ok(json!({"tabId": args["tabId"], "leaseId": "lease", "sessionId": "session"}))
            }
            "browser_cdp" => {
                let chat = self.claimed.lock().unwrap().clone();
                let held = self.mounted.lock().unwrap().contains(&chat.as_str());
                let page = if held {
                    json!({"origin": "https://chatgpt.com", "path": format!("/c/{chat}"), "href": format!("https://chatgpt.com/c/{chat}")})
                } else {
                    json!({"origin": "https://chatgpt.com", "path": "/", "href": "https://chatgpt.com/"})
                };
                Ok(json!({"result": {"value": page}}))
            }
            _ => Ok(json!({})),
        }
    }
}

fn mounting_sweep_at(store: &Store, bridge: &Arc<Mounting>, now_ms: u64) -> Outcome {
    block(tick(true, store, move || now_ms, &tokio::sync::Mutex::new(()), bridge.clone(), identity(), "maha", "acct", &[])).unwrap()
}

#[test]
fn autopilot_cron_absent_tab_is_not_stamped_and_the_next_chat_is_read_in_the_same_tick() {
    let store = Store::default();
    // "b" has an open tab that no longer holds it; "a" is read.
    let bridge = Mounting::new(&["b", "a"]);
    bridge.mount("a");
    let Outcome::Swept(sweep) = mounting_sweep_at(&store, &bridge, 0) else { panic!("the sweep runs") };
    assert_eq!(bridge.claims(), vec!["b", "a"], "the absent tab is probed, then the next chat is read in the same tick");
    assert_eq!(store.paces.borrow()["maha"].last_read_ms, BTreeMap::from([("a".to_owned(), 0)]), "only the read chat is stamped");
    assert!(sweep.waiting.is_empty(), "nothing waits: {:?}", sweep.waiting);

    // Two minutes later the account gap has passed; "a" is inside its own interval, "b" is probed again and not stamped.
    let Outcome::Swept(_) = mounting_sweep_at(&store, &bridge, 120_000) else { panic!("the sweep runs") };
    assert_eq!(bridge.claims(), vec!["b", "a", "b"], "the absent tab does not hold the account gap or its own slot");
    assert_eq!(store.paces.borrow()["maha"].last_read_ms, BTreeMap::from([("a".to_owned(), 0)]));

    // The tab of "b" holds its chat again: at five minutes "b" (never read) is the first chat read.
    bridge.mount("b");
    let Outcome::Swept(_) = mounting_sweep_at(&store, &bridge, 300_000) else { panic!("the sweep runs") };
    assert_eq!(bridge.claims(), vec!["b", "a", "b", "b"], "the chat with its tab is read first");
    assert_eq!(store.paces.borrow()["maha"].last_read_ms.get("b"), Some(&300_000));
}
