//! The bezbrowser MAIN-world page script (`assets/chatgpt-network.js`) saved for one tab of ours.
//! It reads a clone of the page's own answer stream and reports the chat id and the end of the
//! turn; it makes no request. Scoped to our lease, so it never touches the owner's other tabs and
//! dies with the lease. Every call fails open: `false` / `None` when anything refuses.
use super::*;

const SCRIPT: &str = include_str!("../../../../assets/chatgpt-network.js");
const EVENT_LIMIT: u64 = 100;

const PREFIX: &str = "herder-chatgpt-network-";

pub(in crate::adapters::browser) fn script_name(tab: u64) -> String {
    format!("{PREFIX}{tab}")
}

/// Pure: names of our network scripts of this browser whose tab no longer exists. Scripts of other prefixes, of other
/// browsers and of tabs that are still open are never named (a tab that merely changed owner keeps its script).
/// A script younger than this is never an orphan: its tab may not be in the list yet.
const FRESH_MS: u64 = 120_000;

pub(in crate::adapters::browser) fn orphaned(scripts: &Value, live_tabs: &std::collections::HashSet<u64>, browser: &str, now_ms: u64) -> Vec<String> {
    // No tab at all means the list is not to be trusted (the browser is offline, the answer was cut): delete nothing.
    if live_tabs.is_empty() {
        return Vec::new();
    }
    scripts
        .as_array()
        .into_iter()
        .flatten()
        .filter(|script| script["scope"]["browserId"].as_str() == Some(browser))
        .filter(|script| script["updatedAt"].as_u64().is_none_or(|at| now_ms.saturating_sub(at) >= FRESH_MS))
        .filter_map(|script| {
            let name = script["name"].as_str()?;
            let tab = name.strip_prefix(PREFIX)?.parse::<u64>().ok()?;
            (!live_tabs.contains(&tab) && script["scope"]["tabId"].as_u64().is_none_or(|scoped| scoped == tab)).then(|| name.to_owned())
        })
        .collect()
}

/// Pure: a `ready` event at or after `since_ms` is in the list.
fn ready_since(events: &[Value], since_ms: u64) -> bool {
    events.iter().any(|event| event["name"] == "ready" && event["ts"].as_u64().is_some_and(|ts| ts >= since_ms))
}

#[test]
fn a_script_is_ready_only_by_a_fresh_ready_event() {
    use serde_json::json;
    let events = [json!({"name": "ready", "ts": 100}), json!({"name": "conversation", "ts": 300})];
    assert!(ready_since(&events, 100));
    assert!(!ready_since(&events, 101));
    assert!(!ready_since(&[json!({"name": "done", "ts": 500})], 0));
    assert!(!ready_since(&[], 0));
}

#[test]
fn only_our_scripts_of_closed_tabs_of_this_browser_are_orphans() {
    use serde_json::json;
    let live = std::collections::HashSet::from([10u64, 11]);
    let script = |name: &str, browser: &str, tab: u64| json!({"name": name, "updatedAt": 1_000, "scope": {"browserId": browser, "tabId": tab}});
    let scripts = json!([
        script("herder-chatgpt-network-10", "b", 10), // open
        script("herder-chatgpt-network-12", "b", 12), // closed
        script("herder-chatgpt-network-13", "other", 13), // another browser
        script("somebody-elses-script-14", "b", 14), // not ours
        script("herder-chatgpt-network-x", "b", 15), // not a tab id
        script("herder-chatgpt-network-16", "b", 99), // name and scope disagree: leave it
    ]);
    let later = 1_000 + FRESH_MS;
    assert_eq!(orphaned(&scripts, &live, "b", later), vec!["herder-chatgpt-network-12".to_owned()]);
    assert!(orphaned(&json!({"error": "x"}), &live, "b", later).is_empty());
    // A script younger than a couple of minutes may belong to a tab the list does not show yet.
    assert!(orphaned(&scripts, &live, "b", later - 1).is_empty());
    // A list without any tab is a failed read (browser offline), not a browser that closed everything.
    assert!(orphaned(&scripts, &std::collections::HashSet::new(), "b", later).is_empty());
    // Another browser's scripts are never touched, whatever their age.
    assert!(orphaned(&scripts, &live, "nobody", later).is_empty());
}

/// `browser_script_save` answers `armed: true` once the page took the script.
fn armed(reply: &Value) -> bool {
    reply["armed"] == true || reply["script"]["armed"] == true
}

#[test]
fn only_an_armed_reply_counts() {
    use serde_json::json;
    assert!(armed(&json!({"armed": true, "script": {"name": "x"}})));
    assert!(armed(&json!({"script": {"armed": true}})));
    assert!(!armed(&json!({"armed": false, "armError": "timeout"})));
    assert!(!armed(&json!({"script": {"name": "x"}})));
    assert_eq!(script_name(41), "herder-chatgpt-network-41");
}

impl PageConnection {
    /// Save the script into this tab. A page that is already loaded keeps its own reference to
    /// `fetch`, so the caller reloads once when this is not done before the first navigation.
    pub(in crate::adapters::browser) async fn install_network_script(&mut self) -> bool {
        let Self::Bezbrowser { mcp, browser_id, tab, lease, .. } = self else { return false };
        let args = json!({"name": script_name(*tab), "code": SCRIPT, "matches": ["https://chatgpt.com/*"],
            "runAt": "document_start", "world": "MAIN", "scope": {"leaseId": lease.id}, "browserId": browser_id});
        call_mcp(mcp.clone(), "browser_script_save", args).await.is_ok_and(|reply| armed(&reply))
    }

    /// Events after `since` and the next cursor. `None` when the read failed.
    pub(crate) async fn network_events(&mut self, since: u64) -> Option<(Vec<Value>, u64)> {
        let Self::Bezbrowser { mcp, browser_id, tab, .. } = self else { return None };
        let args = json!({"script": script_name(*tab), "browserId": browser_id, "tabId": tab,
            "since": since, "waitMs": 0, "limit": EVENT_LIMIT});
        let reply = call_mcp(mcp.clone(), "browser_script_events", args).await.ok()?;
        Some((reply["events"].as_array()?.clone(), reply["next"].as_u64().unwrap_or(since)))
    }

    /// Whether the script of this tab announced itself (`ready`) since `since_ms`. The record of the script is not
    /// proof: only the event says that the script ran in the document that is loaded now.
    pub(in crate::adapters::browser) async fn network_script_ready(&mut self, since_ms: u64) -> bool {
        match self.network_events(0).await {
            Some((events, _)) => ready_since(&events, since_ms),
            None => false,
        }
    }

    /// Delete our network scripts of tabs that are gone (best effort, at most one sweep a quarter of an hour per
    /// browser): a script outlives its tab unless somebody removes it.
    pub(in crate::adapters::browser) async fn sweep_network_scripts(&mut self) {
        use std::{collections::HashMap, sync::{Mutex, OnceLock}, time::{Duration, Instant}};
        static LAST: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
        let Self::Bezbrowser { mcp, browser_id, .. } = self else { return };
        {
            let mut last = LAST.get_or_init(Default::default).lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if last.get(browser_id).is_some_and(|at| at.elapsed() < Duration::from_secs(900)) {
                return;
            }
            last.insert(browser_id.clone(), Instant::now());
        }
        let Ok(scripts) = call_mcp(mcp.clone(), "browser_script_list", json!({})).await else { return };
        let Ok(tabs) = call_mcp(mcp.clone(), "browser_tabs", json!({"action": "list", "browserId": browser_id})).await else { return };
        let Some(tabs) = tabs["tabs"].as_array() else { return };
        let live = tabs.iter().filter_map(|tab| tab["tabId"].as_u64().or_else(|| tab["id"].as_u64())).collect();
        let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |at| at.as_millis() as u64);
        for name in orphaned(&scripts, &live, browser_id, now_ms) {
            let _ = call_mcp(mcp.clone(), "browser_script_delete", json!({"name": name})).await;
        }
    }

    /// Drop the saved script of this tab (best effort; it also ends with the lease).
    pub(in crate::adapters::browser) async fn remove_network_script(&mut self) {
        let Self::Bezbrowser { mcp, tab, .. } = self else { return };
        let _ = call_mcp(mcp.clone(), "browser_script_delete", json!({"name": script_name(*tab)})).await;
    }
}
