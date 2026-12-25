//! Boundary tests of a mixed sweep: the first chat fails on the bridge (Transport, which pauses the
//! account) and the next chat is read in the same sweep. The fake bezbrowser answers the sweep's own
//! tool calls, so the pace that `cron::tick` saves is the one production stores.
use crate::workflows::autopilot::{
    backoff::Backoff,
    baseline::Baseline,
    cron::{self, Found, Outcome},
    cron_state::PaceStore,
    pace::Pace,
};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive::{ConversationSnapshot, PassiveError};
use crate::application::browser_chat_parent::BrowserMcp;
use crate::application::completion::ParentSinkError;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};

/// Fake per-account store, shareable between threads.
#[derive(Default)]
struct Store {
    paces: Mutex<BTreeMap<String, Pace>>,
}

impl Store {
    fn pace(&self) -> Pace {
        self.paces.lock().unwrap().get("maha").cloned().unwrap_or_default()
    }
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

/// Fake bezbrowser with tab 1 holding chat `b` and tab 2 holding chat `a`. The claim of `b` fails on
/// the bridge; `a` is claimed and its page answers the account check. When `reads_a` is set, the read
/// of `a` answers its conversation; otherwise the read is refused. Every claim is recorded in order.
struct Mixed {
    reads_a: bool,
    claimed: Mutex<String>,
    claims: Mutex<Vec<String>>,
}

impl Mixed {
    fn new(reads_a: bool) -> Arc<Self> {
        Arc::new(Self { reads_a, claimed: Mutex::new(String::new()), claims: Mutex::new(Vec::new()) })
    }

    fn claims(&self) -> Vec<String> {
        self.claims.lock().unwrap().clone()
    }
}

impl BrowserMcp for Mixed {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        match tool {
            "browser_tabs" => Ok(json!({"tabs": [
                {"tabId": 1, "url": "https://chatgpt.com/c/b"},
                {"tabId": 2, "url": "https://chatgpt.com/c/a"},
            ]})),
            "browser_tab_claim" => {
                let chat = if args["tabId"] == 1 { "b" } else { "a" };
                self.claims.lock().unwrap().push(chat.to_owned());
                *self.claimed.lock().unwrap() = chat.to_owned();
                if chat == "b" {
                    return Err(ParentSinkError::unknown("browser_chat_unreachable"));
                }
                Ok(json!({"tabId": args["tabId"], "leaseId": "lease", "sessionId": "session"}))
            }
            "browser_cdp" => {
                let chat = self.claimed.lock().unwrap().clone();
                let expression = args["params"]["expression"].as_str().unwrap_or_default();
                let page = json!({"origin": "https://chatgpt.com", "scope": "acct", "path": format!("/c/{chat}"), "href": format!("https://chatgpt.com/c/{chat}")});
                if chat != "a" || !expression.contains("herder.chatgpt.read") {
                    return Ok(json!({"result": {"value": page}}));
                }
                // The read answer carries the origin and scope the reader validates (the account of these
                // tests is `acct`) and the conversation as its `value`. A refused read names another account.
                let answer = if self.reads_a {
                    json!({"origin": "https://chatgpt.com", "scope": "acct", "value": {"id": "a", "messages": [], "omitted": false}})
                } else {
                    json!({"origin": "https://chatgpt.com", "scope": "other"})
                };
                Ok(json!({"result": {"value": answer}}))
            }
            _ => Ok(json!({})),
        }
    }
}

fn identity() -> CdpTargetIdentity {
    CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: "c".into(), target_id: "t".into() }
}

fn sweep_at(store: &Store, bridge: &Arc<Mixed>, now_ms: u64) -> Outcome {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(cron::tick(true, store, move || now_ms, &tokio::sync::Mutex::new(()), bridge.clone(), identity(), "maha", "acct", &[]))
        .unwrap()
}

#[test]
fn autopilot_mixed_sweep_unprocessed_second_read_is_not_stamped_as_read() {
    let store = Store::default();
    let bridge = Mixed::new(false);
    // "a" is claimed but its read is refused by the account check: its result is not a read to settle.
    let Outcome::Swept(sweep) = sweep_at(&store, &bridge, 0) else { panic!("the sweep runs") };
    assert_eq!(bridge.claims(), vec!["b", "a"], "the failed chat is tried, then the next chat in the same tick");
    assert!(cron::paused_after_sweep(&sweep), "the transport failure of b still pauses the account");
    let pace = store.pace();
    assert_eq!(pace.last_read_ms, BTreeMap::new(), "a chat whose result is not processed is not stamped as read");
    assert!(pace.last_failed_ms.contains_key("b"), "the failed chat keeps its penalty stamp");
}

#[test]
fn autopilot_mixed_sweep_successful_second_read_is_stamped_and_keeps_the_account_reading() {
    let store = Store::default();
    let bridge = Mixed::new(true);
    let Outcome::Swept(sweep) = sweep_at(&store, &bridge, 0) else { panic!("the sweep runs") };
    assert_eq!(bridge.claims(), vec!["b", "a"]);
    assert!(!cron::paused_after_sweep(&sweep), "one unreadable chat must not stop the reads of the others");
    let read_a = sweep.found.iter().find(|found| found.chat.as_deref() == Some("a")).expect("a is in the sweep");
    assert!(matches!(read_a.result, Ok(Some(_))), "a is read successfully: {:?}", read_a.result);
    assert!(cron::settles(true, &read_a.result), "the paused account still settles the successful read of a");
    let pace = store.pace();
    assert_eq!(pace.last_read_ms, BTreeMap::from([("a".to_owned(), 0)]), "the processed read is stamped");
    assert!(pace.last_failed_ms.contains_key("b"), "the failed chat alone waits for its interval");
    assert_eq!(pace.backoff.until_ms, 0, "no pause is stored: {:?}", pace.backoff);
}

/// Live 24.12: a new chat was listed while its first turn still ran, its read failed, and the chat with a fresh
/// `/autopilot` went behind 18 old chats: "retried on the next sweep" came true after a quarter of an hour.
#[test]
fn autopilot_mixed_sweep_new_chat_whose_first_read_failed_is_read_again_on_the_next_minute() {
    let store = Store::default();
    let bridge = Mixed::new(true);
    let Outcome::Swept(_) = sweep_at(&store, &bridge, 0) else { panic!("the sweep runs") };
    assert_eq!(bridge.claims(), vec!["b", "a"]);
    let Outcome::Swept(_) = sweep_at(&store, &bridge, 60_000) else { panic!("the sweep runs") };
    assert_eq!(bridge.claims(), vec!["b", "a", "b"], "b was never read: the next minute tries it again");
}

#[test]
fn autopilot_mixed_sweep_settles_and_stamps_only_the_processed_reads_table() {
    let snapshot = || ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None };
    let found = |chat: &str, result: Result<Option<ConversationSnapshot>, PassiveError>| Found {
        profile: "maha".into(),
        chat: Some(chat.to_owned()),
        result,
        detail: None,
    };
    let mixed = vec![
        found("a", Err(PassiveError::Transport)),
        found("b", Ok(Some(snapshot()))),
    ];
    let refused = vec![
        found("a", Err(PassiveError::Transport)),
        found("b", Err(PassiveError::AccountChanged)),
    ];
    let cases: Vec<(&str, bool, &[Found], Vec<&str>, Vec<&str>)> = vec![
        // An unpaused sweep settles every found chat and stamps every read, as before.
        ("unpaused successful", false, &mixed, vec!["a", "b"], vec!["b"]),
        ("unpaused refused", false, &refused, vec!["a", "b"], vec!["b"]),
        // A paused sweep settles and stamps only the successful read; a refused one waits unprocessed.
        ("paused successful", true, &mixed, vec!["b"], vec!["b"]),
        ("paused refused", true, &refused, vec![], vec![]),
        ("paused no read", true, &[], vec![], vec![]),
    ];
    // The sweep read `b` (its only read); `a` failed on the bridge.
    let read = vec!["b".to_owned()];
    for (name, paused, found, settled, stamped) in cases {
        let settle: Vec<&str> = found.iter().filter(|item| cron::settles(paused, &item.result)).filter_map(|item| item.chat.as_deref()).collect();
        assert_eq!(settle, settled, "{name}: settled");
        let stamp = cron::processed_reads(paused, found, &read);
        let stamp: Vec<&str> = stamp.iter().map(String::as_str).collect();
        assert_eq!(stamp, stamped, "{name}: stamped");
    }
}

#[test]
fn autopilot_mixed_sweep_paused_effects_table() {
    let snapshot = || ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None };
    let baseline = || Baseline { at_ms: 5, chats: vec!["a".to_owned()] };
    let found = |chat: &str, result: Result<Option<ConversationSnapshot>, PassiveError>| Found {
        profile: "maha".into(),
        chat: Some(chat.to_owned()),
        result,
        detail: None,
    };
    // A paused sweep saves no baseline; an unpaused one saves the fresh one, and nothing is fresh otherwise.
    let baselines = [(false, Some(baseline()), Some(baseline())), (true, Some(baseline()), None), (false, None, None), (true, None, None)];
    for (paused, fresh, expected) in baselines {
        assert_eq!(cron::baseline_to_save(paused, fresh), expected, "paused={paused}");
    }
    // The roles and the ask runs are read for an unpaused sweep, and for a paused one only with a successful read to settle.
    let contexts: Vec<(&str, bool, Vec<Found>, bool)> = vec![
        ("unpaused no read", false, vec![], true),
        ("unpaused refused", false, vec![found("a", Err(PassiveError::Transport))], true),
        ("paused successful read", true, vec![found("b", Ok(Some(snapshot())))], true),
        ("paused refused", true, vec![found("a", Err(PassiveError::Transport))], false),
        ("paused no read", true, vec![], false),
    ];
    for (name, paused, found, expected) in contexts {
        assert_eq!(cron::needs_settle_context(paused, &found), expected, "{name}");
    }
}

#[test]
fn autopilot_mixed_sweep_pause_is_judged_at_the_sweep_clock_table() {
    let backoff = |until_ms| Backoff { failures: 1, until_ms };
    let cases = [(0, 0, false), (100, 99, true), (100, 100, false), (100, 101, false)];
    for (until_ms, at_ms, expected) in cases {
        assert_eq!(cron::paused_at(&backoff(until_ms), at_ms), expected, "until={until_ms} at={at_ms}");
    }
}
