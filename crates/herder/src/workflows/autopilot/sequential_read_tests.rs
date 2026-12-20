//! Boundary tests of the sweep read pacing: one chat per tick, stalest first, no overlapping reads,
//! at most one read per `READ_GAP_MS`, and a rate limit ends the sweep. The fake bezbrowser counts
//! every read step and detects overlap; the clock is the `now_ms` each tick is given.
use super::{
    backoff::Backoff,
    cron::{self, Outcome},
    cron_state::PaceStore,
    pace::{Pace, READ_GAP_MS},
};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::application::browser_chat_parent::BrowserMcp;
use crate::application::completion::ParentSinkError;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

const CHATS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

/// How every read step of the fake answers.
#[derive(Clone, Copy)]
enum Reply {
    /// The tab is open but no longer holds the chat: the read is `Absent`, with no failure.
    Absent,
    /// The provider refuses with a retry: the read is `RateLimited`.
    RateLimited { retry_after_ms: u64 },
}

/// Fake bezbrowser with the six chats open. Tab `n` holds `CHATS[n - 1]`. A read starts with its
/// claim step, which is recorded with the sweep time; every read step is counted and checked for overlap.
struct Turns {
    reply: Reply,
    clock: AtomicU64,
    in_flight: AtomicU64,
    overlaps: AtomicU64,
    reads: Mutex<Vec<(u64, String)>>,
}

impl Turns {
    fn new(reply: Reply) -> Arc<Self> {
        Arc::new(Self { reply, clock: AtomicU64::new(0), in_flight: AtomicU64::new(0), overlaps: AtomicU64::new(0), reads: Mutex::new(Vec::new()) })
    }

    fn at(&self, now_ms: u64) {
        self.clock.store(now_ms, Ordering::SeqCst);
    }

    fn reads(&self) -> Vec<(u64, String)> {
        self.reads.lock().unwrap().clone()
    }

    fn overlaps(&self) -> u64 {
        self.overlaps.load(Ordering::SeqCst)
    }

    fn listing() -> Value {
        let tabs: Vec<Value> = CHATS
            .iter()
            .enumerate()
            .map(|(index, chat)| json!({"tabId": index + 1, "url": format!("https://chatgpt.com/c/{chat}")}))
            .collect();
        json!({"tabs": tabs})
    }
}

impl BrowserMcp for Turns {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        if tool == "browser_tabs" {
            return Ok(Self::listing());
        }
        if self.in_flight.fetch_add(1, Ordering::SeqCst) != 0 {
            self.overlaps.fetch_add(1, Ordering::SeqCst);
        }
        // Holds the step open long enough for a second read to show up as an overlap.
        std::thread::sleep(std::time::Duration::from_millis(2));
        if tool == "browser_tab_claim" {
            let tab = usize::try_from(args["tabId"].as_u64().unwrap_or(0)).unwrap();
            let chat = CHATS[tab - 1].to_owned();
            self.reads.lock().unwrap().push((self.clock.load(Ordering::SeqCst), chat));
        }
        let answer = match (self.reply, tool) {
            (Reply::RateLimited { retry_after_ms }, "browser_tab_claim") => Err(ParentSinkError {
                code: "browser_chat_tool_error",
                retry_at: None,
                retry_after_ms: Some(retry_after_ms),
                message: "owner_read_cooling_down".into(),
            }),
            // The tab is claimed, and its page is on the root: the chat is no longer open there, so the read is Absent.
            (_, "browser_tab_claim") => Ok(json!({"tabId": args["tabId"], "leaseId": "lease", "sessionId": "session"})),
            (_, "browser_cdp") => Ok(json!({"result": {"value": {"origin": "https://chatgpt.com", "path": "/", "href": "https://chatgpt.com/"}}})),
            _ => Ok(json!({})),
        };
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        answer
    }
}

/// Fake per-account store.
#[derive(Default)]
struct Store {
    paces: std::cell::RefCell<BTreeMap<String, Pace>>,
}

impl PaceStore for Store {
    fn load(&self, profile: &str) -> io::Result<Pace> {
        Ok(self.paces.borrow().get(profile).cloned().unwrap_or_default())
    }
    fn save(&self, profile: &str, pace: &Pace) -> io::Result<()> {
        self.paces.borrow_mut().insert(profile.to_owned(), pace.clone());
        Ok(())
    }
}

fn identity() -> CdpTargetIdentity {
    CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: "c".into(), target_id: "t".into() }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
}

fn tick_at(store: &Store, bridge: &Arc<Turns>, now_ms: u64) -> Outcome {
    bridge.at(now_ms);
    runtime().block_on(cron::tick(true, store, now_ms, bridge.clone(), identity(), "maha", "acct")).unwrap()
}

fn chats(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn autopilot_sequential_one_read_per_tick_visits_every_chat_stalest_first() {
    let store = Store::default();
    let bridge = Turns::new(Reply::Absent);
    let mut per_tick = Vec::new();
    for tick in 0..7u64 {
        let before = bridge.reads().len();
        tick_at(&store, &bridge, tick * 60_000);
        per_tick.push(bridge.reads()[before..].iter().map(|(_, chat)| chat.clone()).collect::<Vec<_>>());
    }
    let expected: Vec<Vec<String>> = ["a", "b", "c", "d", "e", "f", "a"].iter().map(|chat| vec![(*chat).to_owned()]).collect();
    assert_eq!(per_tick, expected, "one chat per tick, stalest first, round-robin");
    assert_eq!(bridge.overlaps(), 0, "no two reads overlap");
}

#[test]
fn autopilot_sequential_reads_keep_the_account_gap_and_never_overlap() {
    let store = Store::default();
    let bridge = Turns::new(Reply::Absent);
    for tick in 0..6u64 {
        tick_at(&store, &bridge, tick * 60_000);
    }
    let reads = bridge.reads();
    assert_eq!(reads.len(), 6);
    for pair in reads.windows(2) {
        assert!(pair[1].0 - pair[0].0 >= READ_GAP_MS, "reads {pair:?} are closer than {READ_GAP_MS} ms");
    }
    assert_eq!(bridge.overlaps(), 0);
}

#[test]
fn autopilot_sequential_two_overlapping_ticks_read_once_and_never_overlap() {
    let store = Store::default();
    let bridge = Turns::new(Reply::Absent);
    bridge.at(0);
    let first = cron::tick(true, &store, 0, bridge.clone(), identity(), "maha", "acct");
    let second = cron::tick(true, &store, 0, bridge.clone(), identity(), "maha", "acct");
    let (first, second) = runtime().block_on(async { tokio::join!(first, second) });
    assert!(matches!(first.unwrap(), Outcome::Swept(_)));
    assert!(matches!(second.unwrap(), Outcome::Swept(_)));
    assert_eq!(bridge.reads().len(), 1, "the second tick sees the first tick's stamp and does not read again");
    assert_eq!(bridge.overlaps(), 0);
}

#[test]
fn autopilot_sequential_first_tick_after_a_pause_reads_exactly_one_chat() {
    let store = Store::default();
    store.paces.borrow_mut().insert(
        "maha".into(),
        Pace { backoff: Backoff { failures: 3, until_ms: 300_000 }, ..Pace::default() },
    );
    let bridge = Turns::new(Reply::Absent);
    tick_at(&store, &bridge, 300_000);
    assert_eq!(bridge.reads().len(), 1, "the pause has ended: one chat, not six");
    assert_eq!(bridge.reads()[0].1, "a", "the stalest chat (all never read: the first by id)");
}

#[test]
fn autopilot_sequential_a_rate_limited_read_ends_the_sweep_and_leaves_the_rest_waiting() {
    let store = Store::default();
    let bridge = Turns::new(Reply::RateLimited { retry_after_ms: 240_000 });
    let Outcome::Swept(sweep) = tick_at(&store, &bridge, 0) else { panic!("the sweep runs") };
    assert_eq!(bridge.reads().len(), 1, "no chat after the rate-limited read");
    assert_eq!(sweep.waiting, chats(&["b", "c", "d", "e", "f"]));
    assert!(sweep.backoff.until_ms >= 240_000, "the pause follows the retry: {:?}", sweep.backoff);
    assert_eq!(bridge.overlaps(), 0);
}

