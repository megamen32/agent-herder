//! Several chats in one minute tick: every chat the autopilot works through first, then the others.
use super::*;
use crate::adapters::cdp::CdpTargetIdentity;
use crate::application::browser_chat_parent::BrowserMcp;
use crate::application::completion::ParentSinkError;
use crate::workflows::autopilot::{cron::{self, Outcome}, cron_state::PaceStore};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, sync::{Arc, Mutex}};

const CHATS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

#[derive(Default)]
struct Store(Mutex<Pace>);

impl PaceStore for Store {
    fn load(&self, _profile: &str) -> io::Result<Pace> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn save(&self, _profile: &str, pace: &Pace) -> io::Result<()> {
        *self.0.lock().unwrap() = pace.clone();
        Ok(())
    }
}

/// Six open chats that answer their conversation; a claim of `limited` is refused with a retry.
#[derive(Default)]
struct Browser {
    limited: Option<&'static str>,
    claims: Mutex<Vec<String>>,
}

impl BrowserMcp for Browser {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        match tool {
            "browser_tabs" => {
                let tab = |(index, chat): (usize, &&str)| json!({"tabId": index + 1, "url": format!("https://chatgpt.com/c/{chat}")});
                Ok(json!({"tabs": CHATS.iter().enumerate().map(tab).collect::<Vec<_>>()}))
            }
            "browser_tab_claim" => {
                let chat = CHATS[args["tabId"].as_u64().unwrap() as usize - 1];
                self.claims.lock().unwrap().push(chat.to_owned());
                if self.limited == Some(chat) {
                    return Err(ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: Some(240_000), message: "owner_read_cooling_down".into() });
                }
                Ok(json!({"tabId": args["tabId"], "leaseId": "lease", "sessionId": "session"}))
            }
            "browser_cdp" => {
                let chat = self.claims.lock().unwrap().last().unwrap().clone();
                let read = args["params"]["expression"].as_str().unwrap_or_default().contains("herder.chatgpt.read");
                let value = if read {
                    json!({"origin": "https://chatgpt.com", "scope": "acct", "value": {"id": chat, "messages": [], "omitted": false}})
                } else {
                    json!({"origin": "https://chatgpt.com", "scope": "acct", "path": format!("/c/{chat}"), "href": format!("https://chatgpt.com/c/{chat}")})
                };
                Ok(json!({"result": {"value": value}}))
            }
            _ => Ok(json!({})),
        }
    }
}

fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// The chats claimed in one tick at `now_ms`, in order.
fn tick(store: &Store, browser: &Arc<Browser>, now_ms: u64, active: &[&str]) -> Vec<String> {
    let identity = CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: "c".into(), target_id: "t".into() };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let outcome = runtime
        .block_on(cron::tick(true, store, move || now_ms, &tokio::sync::Mutex::new(()), browser.clone(), identity, "maha", "acct", &ids(active)))
        .unwrap();
    assert!(matches!(outcome, Outcome::Swept(_)));
    std::mem::take(&mut *browser.claims.lock().unwrap())
}

/// Every chat was read once, long ago, so no chat is new.
fn all_read_at(at_ms: u64) -> Store {
    Store(Mutex::new(Pace { last_read_ms: CHATS.iter().map(|chat| ((*chat).to_owned(), at_ms)).collect(), ..Pace::default() }))
}

#[test]
fn autopilot_working_reads_every_run_is_read_every_minute() {
    let (store, browser) = (all_read_at(0), Arc::new(Browser::default()));
    let start = 1_000_000;
    for minute in 0..5 {
        let claims = tick(&store, &browser, start + minute * 60_000, &["b", "d", "e"]);
        let of = |chat: &str| claims.iter().filter(|claim| *claim == chat).count();
        assert_eq!((of("b"), of("d"), of("e")), (1, 1, 1), "minute {minute}: {claims:?}");
        assert!(claims.len() <= PER_TICK, "a tick stays bounded: {claims:?}");
    }
}

/// Live 25.12: `/autopilot` sent in a chat herder had already read once waited behind the other idle chats, one
/// of them per five minutes while runs were open, and the chat's tab was closed before its turn came.
#[test]
fn autopilot_working_reads_a_command_in_a_known_chat_is_seen_within_minutes_beside_open_runs() {
    let (store, browser) = (all_read_at(0), Arc::new(Browser::default()));
    let mut seen = std::collections::BTreeSet::new();
    for minute in 0..2 {
        seen.extend(tick(&store, &browser, 1_000_000 + minute * 60_000, &["b", "d"]));
    }
    assert_eq!(seen.into_iter().collect::<Vec<_>>(), ids(&CHATS), "every open chat was read in two minutes");
}

#[test]
fn autopilot_working_reads_a_tick_without_runs_reads_the_idle_chats_once_per_interval() {
    let (store, browser) = (all_read_at(0), Arc::new(Browser::default()));
    assert_eq!(tick(&store, &browser, 1_000_000, &[]).len(), PER_TICK);
    assert_eq!(tick(&store, &browser, 1_060_000, &[]), ids(&["f"]), "the chats read a minute ago wait their interval");
}

/// Live 25.12 16:56 to 17:02: the first read of three new chats failed while their page was loading. Every minute
/// herder opened another old chat, never read by the autopilot, which took the tick's first read, so the new chats
/// and their `/autopilot` were not tried again.
#[test]
fn autopilot_working_reads_a_chat_whose_first_read_failed_is_tried_again_beside_new_tabs() {
    let failed = BTreeMap::from([("a".to_owned(), 800_000), ("b".to_owned(), 860_000)]);
    let read = ["c", "d", "e"].map(|chat| (chat.to_owned(), 900_000));
    let store = Store(Mutex::new(Pace { last_read_ms: BTreeMap::from(read), last_failed_ms: failed, ..Pace::default() }));
    let browser = Arc::new(Browser::default());
    assert_eq!(tick(&store, &browser, 1_000_000, &[]), ids(&["f", "a"]), "one such chat per tick, the stalest");
    assert_eq!(tick(&store, &browser, 1_060_000, &[]), ids(&["b"]));
}

#[test]
fn autopilot_working_reads_a_rate_limit_ends_the_tick() {
    let store = Store(Mutex::new(Pace { last_read_ms: BTreeMap::from([("a".into(), 1), ("b".into(), 2), ("c".into(), 3), ("d".into(), 900_000), ("e".into(), 900_000), ("f".into(), 900_000)]), ..Pace::default() }));
    let browser = Arc::new(Browser { limited: Some("b"), ..Browser::default() });
    assert_eq!(tick(&store, &browser, 1_000_000, &["a", "b", "c"]), ids(&["a", "b"]));
}

#[test]
fn autopilot_working_reads_next_table() {
    let state = Pace { last_read_ms: BTreeMap::from([("a".into(), 10), ("b".into(), 5), ("c".into(), 99_000)]), ..Pace::default() };
    let listed = ids(&["a", "b", "c"]);
    let now = 100_000;
    let cases: Vec<(&str, &[&str], &[&str], usize, u64, Option<&str>)> = vec![
        ("the first read is not ours", &["a", "b"], &[], 0, now, None),
        ("the stalest run", &["a", "b"], &["d"], 1, now, Some("b")),
        ("touched in this tick", &["a", "b"], &["b"], 1, now, Some("a")),
        ("read a second ago", &["c"], &["d"], 1, now, None),
        ("no run", &[], &["d"], 1, now, None),
        ("a run without a tab", &["x"], &["d"], 1, now, None),
        ("a run goes before a staler idle chat", &["a"], &["d"], 1, now, Some("a")),
        ("enough for one tick", &["a", "b"], &["d"], PER_TICK, now, None),
        ("the budget is over", &["a", "b"], &["d"], 1, now - BUDGET_MS, None),
    ];
    for (name, active, touched, read, started, expected) in cases {
        assert_eq!(next(&listed, &state, now, &ids(active), &ids(touched), read, started).as_deref(), expected, "{name}");
    }
    // Idle chats follow the runs, the stalest first, each at its own longer interval. One chat whose every read
    // failed goes before them, and a second one waits for another tick.
    let later = 400_000;
    let failed = Pace { last_failed_ms: BTreeMap::from([("dead".into(), 1), ("dead2".into(), 2)]), ..state.clone() };
    let idle: Vec<(&str, &[&str], Pace, Option<&str>)> = vec![
        ("the stalest idle chat", &[], state.clone(), Some("b")),
        ("then the next", &["b"], state, Some("a")),
        ("a chat never read goes before them", &["c"], failed.clone(), Some("dead")),
        ("one such chat in a tick", &["c", "dead"], failed.clone(), Some("b")),
        ("the second one waits", &["a", "b", "c", "dead"], failed, None),
    ];
    let listed = ids(&["a", "b", "c", "dead", "dead2"]);
    for (name, touched, state, expected) in idle {
        let listed: Vec<String> = listed.iter().filter(|chat| !chat.starts_with("dead") || !state.last_failed_ms.is_empty()).cloned().collect();
        assert_eq!(next(&listed, &state, later, &[], &ids(touched), 1, later).as_deref(), expected, "{name}");
    }
}

#[test]
fn autopilot_working_reads_after_table() {
    let read = ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None };
    let cases = [
        ("read", Ok(Some(read)), After::Read),
        ("no tab", Ok(None), After::NotRead),
        ("dead tab", Err(PassiveError::Transport), After::NotRead),
        ("cooldown", Err(PassiveError::RateLimited(Some(1))), After::Stop),
        ("rate limit", Err(PassiveError::RateLimited(None)), After::Stop),
        ("other account", Err(PassiveError::AccountChanged), After::Stop),
        ("two tabs", Err(PassiveError::Duplicate), After::Stop),
    ];
    for (name, result, expected) in cases {
        assert_eq!(after(&result), expected, "{name}");
    }
}
