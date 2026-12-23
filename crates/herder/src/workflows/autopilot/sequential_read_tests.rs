//! Boundary tests of the sweep read pacing: one chat per tick, stalest first, no overlapping reads,
//! at most one read per `READ_GAP_MS`, and a rate limit ends the sweep. The fake bezbrowser counts
//! every read step and records the clock at each claim. A read can be held open until the test
//! releases it, so overlap and waiting are ordered by events, never by wall-clock time.
use super::{
    backoff::Backoff,
    cron::{self, Outcome},
    cron_state::PaceStore,
    pace::{BASE_MS, Pace, READ_GAP_MS},
};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::application::browser_chat_parent::BrowserMcp;
use crate::application::completion::ParentSinkError;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    sync::{
        Arc, Mutex, mpsc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

const CHATS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

/// How every read step of the fake answers.
#[derive(Clone, Copy)]
enum Reply {
    /// The tab holds the chat, but the account check refuses it: an attempted read (`AccountChanged`),
    /// not pressure. An absent tab is not a read and would not stamp the chat, so the pacing needs this.
    Refused,
    /// The provider refuses with a retry: the read is `RateLimited`.
    RateLimited { retry_after_ms: u64 },
    /// The tab of `chat` is dead: its claim fails with a bridge error, which is `Transport`. Every
    /// other chat is refused as in `Refused`.
    Dead { chat: &'static str },
}

/// The fake's next chat step: it reports that it entered, then waits until the test releases it.
struct Hold {
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

/// Fake bezbrowser with the six chats open. Tab `n` holds `CHATS[n - 1]`. A read starts with its
/// claim step, which is recorded with the clock at that moment; every chat step is counted and
/// checked for overlap.
struct Turns {
    reply: Reply,
    claimed: Mutex<String>,
    clock: Arc<AtomicU64>,
    in_flight: AtomicU64,
    overlaps: AtomicU64,
    steps: AtomicU64,
    hold: Mutex<Option<Hold>>,
    reads: Mutex<Vec<(u64, String)>>,
}

impl Turns {
    fn new(reply: Reply) -> Arc<Self> {
        Arc::new(Self {
            reply,
            claimed: Mutex::new(String::new()),
            clock: Arc::new(AtomicU64::new(0)),
            in_flight: AtomicU64::new(0),
            overlaps: AtomicU64::new(0),
            steps: AtomicU64::new(0),
            hold: Mutex::new(None),
            reads: Mutex::new(Vec::new()),
        })
    }

    fn set(&self, now_ms: u64) {
        self.clock.store(now_ms, Ordering::SeqCst);
    }

    /// Holds the next chat step open. Returns the receiver that reports the step entered, and the
    /// sender that releases it.
    fn hold_next_step(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *self.hold.lock().unwrap() = Some(Hold { entered: entered_tx, release: Mutex::new(release_rx) });
        (entered_rx, release_tx)
    }

    fn reads(&self) -> Vec<(u64, String)> {
        self.reads.lock().unwrap().clone()
    }

    fn steps(&self) -> u64 {
        self.steps.load(Ordering::SeqCst)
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
        self.steps.fetch_add(1, Ordering::SeqCst);
        if self.in_flight.fetch_add(1, Ordering::SeqCst) != 0 {
            self.overlaps.fetch_add(1, Ordering::SeqCst);
        }
        if tool == "browser_tab_claim" {
            let tab = usize::try_from(args["tabId"].as_u64().unwrap_or(0)).unwrap();
            let chat = CHATS[tab - 1].to_owned();
            *self.claimed.lock().unwrap() = chat.clone();
            self.reads.lock().unwrap().push((self.clock.load(Ordering::SeqCst), chat));
        }
        let held = self.hold.lock().unwrap().take();
        if let Some(hold) = held {
            hold.entered.send(()).unwrap();
            let _ = hold.release.lock().unwrap().recv();
        }
        let answer = match (self.reply, tool) {
            (Reply::RateLimited { retry_after_ms }, "browser_tab_claim") => Err(ParentSinkError {
                code: "browser_chat_tool_error",
                retry_at: None,
                retry_after_ms: Some(retry_after_ms),
                message: "owner_read_cooling_down".into(),
            }),
            (Reply::Dead { chat }, "browser_tab_claim") if self.claimed.lock().unwrap().as_str() == chat => {
                Err(ParentSinkError::unknown("browser_chat_unreachable"))
            }
            (_, "browser_tab_claim") => Ok(json!({"tabId": args["tabId"], "leaseId": "lease", "sessionId": "session"})),
            // The claimed page shows its own chat; the account check then refuses it.
            (_, "browser_cdp") => {
                let chat = self.claimed.lock().unwrap().clone();
                Ok(json!({"result": {"value": {"origin": "https://chatgpt.com", "path": format!("/c/{chat}"), "href": format!("https://chatgpt.com/c/{chat}")}}}))
            }
            _ => Ok(json!({})),
        };
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        answer
    }
}

/// Fake per-account store, shareable between threads.
#[derive(Default)]
struct Store {
    paces: Mutex<BTreeMap<String, Pace>>,
}

impl PaceStore for Store {
    fn load(&self, profile: &str) -> io::Result<Pace> {
        Ok(self.paces.lock().unwrap().get(profile).cloned().unwrap_or_default())
    }
    fn save(&self, profile: &str, pace: &Pace) -> io::Result<()> {
        self.paces.lock().unwrap().insert(profile.to_owned(), pace.clone());
        Ok(())
    }
}

fn identity() -> CdpTargetIdentity {
    CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: "c".into(), target_id: "t".into() }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
}

/// The clock the fake holds: each tick reads it when it needs the time.
fn clock_of(bridge: &Arc<Turns>) -> impl Fn() -> u64 + Sync + Send + 'static {
    let clock = bridge.clock.clone();
    move || clock.load(Ordering::SeqCst)
}

/// One sweep at `now_ms`, on a turn of its own.
fn tick_at(store: &Store, bridge: &Arc<Turns>, now_ms: u64) -> Outcome {
    bridge.set(now_ms);
    runtime()
        .block_on(cron::tick(true, store, clock_of(bridge), &tokio::sync::Mutex::new(()), bridge.clone(), identity(), "maha", "acct", &[]))
        .unwrap()
}

/// Starts a sweep on its own thread, on the turn `turn`, with its first chat step held. Returns
/// once that step has entered, so the sweep holds the turn; the sender releases the held step.
fn held_sweep(
    store: &Arc<Store>,
    turn: &Arc<tokio::sync::Mutex<()>>,
    bridge: &Arc<Turns>,
) -> (thread::JoinHandle<Outcome>, mpsc::Sender<()>) {
    let (entered, release) = bridge.hold_next_step();
    let (store, turn, bridge) = (store.clone(), turn.clone(), bridge.clone());
    let sweep = thread::spawn(move || {
        runtime()
            .block_on(cron::tick(true, &*store, clock_of(&bridge), &*turn, bridge.clone(), identity(), "maha", "acct", &[]))
            .unwrap()
    });
    entered.recv().unwrap();
    (sweep, release)
}

fn chats(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn autopilot_sequential_one_read_per_tick_visits_every_chat_stalest_first() {
    let store = Store::default();
    let bridge = Turns::new(Reply::Refused);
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
    let bridge = Turns::new(Reply::Refused);
    for tick in 0..6u64 {
        tick_at(&store, &bridge, tick * READ_GAP_MS);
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
    let store = Arc::new(Store::default());
    let turn = Arc::new(tokio::sync::Mutex::new(()));
    let bridge = Turns::new(Reply::Refused);
    let (first, release) = held_sweep(&store, &turn, &bridge);
    let steps_while_held = bridge.steps();
    let second = cron::tick(true, &*store, clock_of(&bridge), &*turn, bridge.clone(), identity(), "maha", "acct", &[]);
    let (second, ()) = runtime().block_on(async {
        tokio::join!(second, async {
            // The second tick has been polled and waits for the turn: no chat step of it has run.
            assert_eq!(bridge.steps(), steps_while_held, "the second tick must wait for the first sweep's turn");
            release.send(()).unwrap();
        })
    });
    assert!(matches!(first.join().unwrap(), Outcome::Swept(_)));
    assert!(matches!(second.unwrap(), Outcome::Swept(_)));
    assert_eq!(bridge.reads().len(), 1, "the second tick sees the first tick's stamp and does not read again");
    assert_eq!(bridge.overlaps(), 0);
}

#[test]
fn autopilot_sequential_a_tick_that_waited_for_the_turn_stamps_its_read_at_the_clock_after_the_wait() {
    let store = Arc::new(Store::default());
    let turn = Arc::new(tokio::sync::Mutex::new(()));
    let bridge = Turns::new(Reply::Refused);
    // The first sweep reads "a" at 0 s and holds the turn inside that read.
    bridge.set(0);
    let (first, release) = held_sweep(&store, &turn, &bridge);
    // The second sweep is called at 100 s and waits for the turn. The clock reaches the end of the
    // account gap before the first read is released, so the second sweep starts its own read then,
    // not at its call.
    bridge.set(100_000);
    let second = cron::tick(true, &*store, clock_of(&bridge), &*turn, bridge.clone(), identity(), "maha", "acct", &[]);
    let (second, ()) = runtime().block_on(async {
        tokio::join!(second, async {
            bridge.set(READ_GAP_MS + 5_000);
            release.send(()).unwrap();
        })
    });
    assert!(matches!(first.join().unwrap(), Outcome::Swept(_)));
    assert!(matches!(second.unwrap(), Outcome::Swept(_)));
    assert_eq!(bridge.reads(), vec![(0, "a".to_owned()), (READ_GAP_MS + 5_000, "b".to_owned())], "the second sweep reads b when its read starts");
    // One second short of the account gap after b's read started: no third read.
    let Outcome::Swept(_) = tick_at(&store, &bridge, 2 * READ_GAP_MS + 4_000) else { panic!("the third sweep runs") };
    assert_eq!(bridge.reads().len(), 2, "no read starts inside {READ_GAP_MS} ms of the previous read's start");
}

#[test]
fn autopilot_sequential_first_tick_after_a_pause_reads_exactly_one_chat() {
    let store = Store::default();
    store.paces.lock().unwrap().insert(
        "maha".into(),
        Pace { backoff: Backoff { failures: 3, until_ms: 300_000 }, ..Pace::default() },
    );
    let bridge = Turns::new(Reply::Refused);
    tick_at(&store, &bridge, 300_000);
    assert_eq!(bridge.reads().len(), 1, "the pause has ended: one chat, not six");
    assert_eq!(bridge.reads()[0].1, "a", "the stalest chat (all never read: the first by id)");
}

#[test]
fn autopilot_sequential_a_dead_tab_is_penalised_and_the_next_chat_is_read_in_the_same_tick() {
    let store = Store::default();
    let bridge = Turns::new(Reply::Dead { chat: "a" });
    let Outcome::Swept(_) = tick_at(&store, &bridge, 0) else { panic!("the sweep runs") };
    let claimed: Vec<String> = bridge.reads().into_iter().map(|(_, chat)| chat).collect();
    assert_eq!(claimed, chats(&["a", "b"]), "the dead chat is tried, then the next chat is read in the same tick");
    // The failed "a" holds neither the read gap nor its chat slot beyond its penalty: the first minute's pause.
    let Outcome::Swept(_) = tick_at(&store, &bridge, BASE_MS) else { panic!("the sweep runs") };
    // "b" was refused while the dead tab paused the account: it was not processed, so it is not stamped
    // as read and is the stalest chat again. The dead chat "a" keeps its penalty and waits at the end.
    assert_eq!(bridge.reads()[2].1, "b", "the unprocessed chat is not stamped, so it is read again before the others");
    assert_eq!(bridge.overlaps(), 0);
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
