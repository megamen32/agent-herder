//! The bezbrowser MAIN-world page script (`assets/chatgpt-network.js`) saved for one tab of ours.
//! It reads a clone of the page's own answer stream and reports the chat id and the end of the
//! turn; it makes no request. Scoped to our lease, so it never touches the owner's other tabs and
//! dies with the lease. Every call fails open: `false` / `None` when anything refuses.
use super::*;

const SCRIPT: &str = include_str!("../../../../assets/chatgpt-network.js");

/// The hash of the script file (12 hex characters): the page's `ready` event carries it.
fn script_version() -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(SCRIPT.as_bytes()).iter().take(6).map(|byte| format!("{byte:02x}")).collect()
}

/// The code that is saved: the file with its own hash in it.
fn script_code() -> String {
    SCRIPT.replace("@@VERSION@@", &script_version())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::adapters::browser) enum ScriptState {
    /// No `ready` of the loaded document.
    Missing,
    /// The loaded document runs another version (or one that names none): it still works, and is heard.
    Old,
    Current,
}

/// Pure: what the `ready` events since `since_ms` say about the script of the loaded document.
fn script_state(events: &[Value], since_ms: u64, version: &str) -> ScriptState {
    let mut ready = events.iter().filter(|event| event["name"] == "ready" && event["ts"].as_u64().is_some_and(|ts| ts >= since_ms)).peekable();
    if ready.peek().is_none() {
        return ScriptState::Missing;
    }
    if ready.any(|event| event["data"]["version"] == version) { ScriptState::Current } else { ScriptState::Old }
}

/// Pure: whether the tab goes on with the script it has: the current one, or an old one when this claim is not for a send
/// (a reload of a tab for a new version happens at the next send into it, never at a poll).
fn keeps_script(state: ScriptState, for_send: bool) -> bool {
    match state {
        ScriptState::Current => true,
        ScriptState::Old => !for_send,
        ScriptState::Missing => false,
    }
}

/// Pure: a tab that is not reloaded still gets the scope of its script checked when a copy runs in the document.
fn heard_anyway(state: ScriptState) -> bool {
    state != ScriptState::Missing
}

#[test]
fn a_busy_tab_with_an_old_copy_still_gets_its_scope_checked() {
    for (state, expected) in [(ScriptState::Old, true), (ScriptState::Current, true), (ScriptState::Missing, false)] {
        assert_eq!(heard_anyway(state), expected, "{state:?}");
    }
    // The reload that cannot happen (busy tab, or one just reloaded) is the case this guards.
    assert!(!needs_reload(false, false, None) && !needs_reload(false, true, Some(1)));
}

#[test]
fn table_the_script_of_a_document_is_missing_old_or_current() {
    use serde_json::json;
    let ready = |ts: u64, version: Option<&str>| json!({"name": "ready", "ts": ts, "data": {"version": version}});
    for (events, expected) in [
        (vec![], ScriptState::Missing),
        (vec![ready(50, Some("v1"))], ScriptState::Missing),
        (vec![ready(150, Some("v1"))], ScriptState::Current),
        (vec![ready(150, Some("v0"))], ScriptState::Old),
        (vec![ready(150, None)], ScriptState::Old),
        (vec![ready(150, Some("v0")), ready(160, Some("v1"))], ScriptState::Current),
    ] {
        assert_eq!(script_state(&events, 100, "v1"), expected, "{events:?}");
    }
}

#[test]
fn an_old_script_is_kept_at_a_poll_and_replaced_only_at_a_send_and_the_code_names_its_version() {
    for (state, for_send, expected) in [
        (ScriptState::Current, true, true),
        (ScriptState::Current, false, true),
        (ScriptState::Old, false, true),
        (ScriptState::Old, true, false),
        (ScriptState::Missing, false, false),
        (ScriptState::Missing, true, false),
    ] {
        assert_eq!(keeps_script(state, for_send), expected, "{state:?} {for_send}");
    }
    assert!(SCRIPT.contains("@@VERSION@@"));
    let code = script_code();
    assert!(!code.contains("@@VERSION@@") && code.contains(&script_version()));
    assert_eq!(script_version().len(), 12);
}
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
    // The bridge's answer to a list is a bare array in the text and `{"value": [...]}` in the structured content (live 24.12:
    // the runner saw no rows, so no script of a closed tab was ever deleted).
    scripts
        .as_array()
        .or_else(|| scripts["value"].as_array())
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

/// How long a tab that was reloaded for its script is left alone, whatever its script does.
const RELOAD_AGAIN_MS: u64 = 600_000;

/// In addition to a known empty composer and no answer stream (see `chatgpt::reload`), every prompt
/// of the list must have a final response before replacing the document for a new script version.
const CALM_JS: &str = r#"(() => { try { const q = s => document.querySelectorAll(s);
  return q('main [data-accepted-prompt-id]').length === q('main [data-final-response]').length;
} catch { return false; } })()"#;

/// Pure: whether a tab whose script is not ready is loaded once more.
pub(in crate::adapters::browser) fn needs_reload(ready: bool, calm: bool, reloaded_ms_ago: Option<u64>) -> bool {
    !ready && calm && reloaded_ms_ago.is_none_or(|ago| ago >= RELOAD_AGAIN_MS)
}

#[test]
fn a_tab_without_its_script_is_reloaded_only_when_calm_and_not_again_for_a_while() {
    for (ready, calm, ago, expected) in [
        (false, true, None, true),
        (false, true, Some(RELOAD_AGAIN_MS), true),
        (false, true, Some(RELOAD_AGAIN_MS - 1), false),
        (false, false, None, false),
        (true, true, None, false),
    ] {
        assert_eq!(needs_reload(ready, calm, ago), expected, "{ready} {calm} {ago:?}");
    }
}

/// Pure: the events of the script saved under `scope` reach us while `lease` holds the tab: it is saved for this lease or
/// for the tab itself. A scope that cannot be read does not count (the script is then saved again, which costs nothing).
/// Always asked of the bridge: several processes of ours save the script of a tab, each for its own lease.
fn heard(scope: &Value, lease: &str) -> bool {
    scope["tabId"].is_u64() && scope["leaseId"].as_str().is_none_or(|saved| saved == lease)
}

/// Pure: a script of a tab of ours that still names a lease (saved before bridge 0.8.6) is saved again for the tab, so
/// that it survives a release. A found tab keeps the script bound to its lease on purpose.
fn rebind_needed(scope: &Value, ours: bool) -> bool {
    ours && scope["leaseId"].is_string()
}

#[test]
fn only_a_script_of_our_own_tab_that_still_names_a_lease_is_bound_again() {
    use serde_json::json;
    for (scope, ours, expected) in [
        (json!({"tabId": 41, "leaseId": "l1"}), true, true),
        (json!({"tabId": 41}), true, false),
        (json!({"tabId": 41, "leaseId": "l1"}), false, false),
        (Value::Null, true, false),
    ] {
        assert_eq!(rebind_needed(&scope, ours), expected, "{scope} ours={ours}");
    }
}

#[test]
fn table_a_script_is_heard_under_its_own_lease_or_when_saved_for_the_tab() {
    use serde_json::json;
    for (scope, expected) in [
        (json!({"tabId": 41, "leaseId": "l1"}), true),
        (json!({"tabId": 41}), true),
        (json!({"tabId": 41, "leaseId": "l0"}), false),
        (Value::Null, false),
    ] {
        assert_eq!(heard(&scope, "l1"), expected, "{scope}");
    }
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
    // The structured content of the bridge wraps the array.
    assert_eq!(orphaned(&json!({"value": scripts}), &live, "b", later), vec!["herder-chatgpt-network-12".to_owned()]);
    // A script younger than a couple of minutes may belong to a tab the list does not show yet.
    assert!(orphaned(&scripts, &live, "b", later - 1).is_empty());
    // A list without any tab is a failed read (browser offline), not a browser that closed everything.
    assert!(orphaned(&scripts, &std::collections::HashSet::new(), "b", later).is_empty());
    // Another browser's scripts are never touched, whatever their age.
    assert!(orphaned(&scripts, &live, "nobody", later).is_empty());
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scope {
    Tab,
    Both,
    Lease,
}

/// Pure: the `scope` of a script save.
fn scope_of(tab: u64, lease: &str, scope: Scope) -> Value {
    match scope {
        Scope::Tab => serde_json::json!({"tabId": tab}),
        Scope::Both => serde_json::json!({"leaseId": lease, "tabId": tab}),
        Scope::Lease => serde_json::json!({"leaseId": lease}),
    }
}

#[test]
fn a_found_tab_is_saved_for_the_lease_and_the_tab_a_new_one_for_the_tab() {
    assert_eq!(scope_of(41, "l1", Scope::Tab), serde_json::json!({"tabId": 41}));
    assert_eq!(scope_of(41, "l1", Scope::Both), serde_json::json!({"leaseId": "l1", "tabId": 41}));
    assert_eq!(scope_of(41, "l1", Scope::Lease), serde_json::json!({"leaseId": "l1"}));
}

/// `browser_script_save` answers `armed: true` once the page took the script.
fn armed(reply: &Value) -> bool {
    reply["armed"] == true || reply["script"]["armed"] == true
}

/// A script bound to a tab is not injected into the loaded page at once (no `armed`): it is saved, and it runs in the next
/// document of the tab, which is the one the caller loads right after. A lease-bound script must be `armed`.
fn accepted(reply: &Value, bound_to_tab: bool) -> bool {
    armed(reply) || bound_to_tab && reply["revision"].is_u64()
}

#[test]
fn a_saved_tab_script_counts_and_a_saved_lease_script_needs_armed() {
    use serde_json::json;
    assert!(accepted(&json!({"revision": 8024}), true));
    assert!(accepted(&json!({"armed": true}), false));
    assert!(!accepted(&json!({"revision": 8024}), false));
    assert!(!accepted(&json!({"armed": false}), false));
    assert!(!accepted(&json!({"error": "invalid"}), true));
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

const RING_PAGE: u64 = 500;
/// How many pages of the ring one read walks (the ring is read from its start; the newest event comes last).
const RING_PAGES: usize = 12;

/// The events of the browser's ring that name `chat`, whichever tab emitted them: the script of every ChatGPT tab of the
/// profile reports there. `None` when the ring cannot be read. No request to the site.
pub(in crate::adapters::browser) async fn ring_events(mcp: Arc<dyn BrowserMcp + Send + Sync>, browser: &str, chat: &str) -> Option<Vec<Value>> {
    let mut items: Vec<Value> = Vec::new();
    let mut since = 0u64;
    for _ in 0..RING_PAGES {
        let reply = call_mcp(mcp.clone(), "browser_script_events", json!({"browserId": browser, "since": since, "waitMs": 0, "limit": RING_PAGE})).await.ok()?;
        let page = reply["events"].as_array()?;
        let next = reply["next"].as_u64().unwrap_or(since);
        items.extend(page.iter().filter(|event| about(event, chat)).cloned());
        if page.len() < RING_PAGE as usize || next <= since {
            break;
        }
        since = next;
    }
    Some(super::settled::complete(items, chat))
}

/// The events called `name` of the browser's ring after `since`, whichever tab emitted them, and the cursor after them.
/// `None` when the ring cannot be read. No request to the site.
pub(in crate::adapters::browser) async fn named_events(mcp: Arc<dyn BrowserMcp + Send + Sync>, browser: &str, name: &str, since: u64, page: usize, pages: usize) -> Option<(Vec<Value>, u64)> {
    let (mut items, mut since) = (Vec::new(), since);
    for _ in 0..pages {
        let reply = call_mcp(mcp.clone(), "browser_script_events", json!({"browserId": browser, "name": name, "since": since, "waitMs": 0, "limit": page})).await.ok()?;
        let events = reply["events"].as_array()?;
        let next = reply["next"].as_u64().unwrap_or(since);
        // An older bridge may not know the filter.
        items.extend(events.iter().filter(|event| event["name"] == name).cloned());
        let more = events.len() >= page && next > since;
        since = next;
        if !more {
            break;
        }
    }
    Some((items, since))
}

/// Pure: the event is of `chat`, or says that the bridge dropped events (it names no chat: any of them may miss one).
fn about(event: &Value, chat: &str) -> bool {
    event["data"]["conversationId"] == chat || event["name"].as_str().is_some_and(|name| name == "dropped" || name.ends_with(".dropped"))
}

#[test]
fn the_events_of_a_chat_include_the_notice_of_dropped_ones() {
    let event = |name: &str, data: Value| json!({"name": name, "data": data});
    for (event, expected) in [
        (event("done", json!({"conversationId": "c"})), true),
        (event("done", json!({"conversationId": "d"})), false),
        (event("bezbrowser.dropped", json!({"count": 2})), true),
        (event("ready", json!({})), false),
    ] {
        assert_eq!(about(&event, "c"), expected, "{event}");
    }
}

impl PageConnection {
    /// The events of the browser's ring about `chat` (see `ring_events`); `None` for a connection without bezbrowser.
    pub(crate) async fn ring_events(&mut self, chat: &str) -> Option<Vec<Value>> {
        let Self::Bezbrowser { mcp, browser_id, .. } = self else { return None };
        ring_events(mcp.clone(), browser_id, chat).await
    }

    /// Save the script into this tab. A page that is already loaded keeps its own reference to
    /// `fetch`, so the caller reloads once when this is not done before the first navigation.
    ///
    /// `ours`: a tab we opened or one that carries our route label gets a script bound to the TAB, which outlives our
    /// lease (a script bound to a lease stops, and its events are dropped, when the runner releases the tab: every turn
    /// after the first one went unseen). Any other tab (the owner's own, found by a read) keeps the script bound to the
    /// lease: it ends with it.
    pub(in crate::adapters::browser) async fn install_network_script(&mut self, ours: bool) -> bool {
        let Self::Bezbrowser { mcp, browser_id, tab, lease, .. } = self else { return false };
        // Bridge 0.8.6: a save with BOTH `leaseId` and `tabId` injects the script into the loaded page at once and keeps the
        // scope of the TAB (the lease only confirms the right to save): it survives a release and a change of lease. A tab we
        // opened is loaded after the save, so the tab alone is enough. The lease alone is the fallback of an older bridge.
        let scopes = if ours { vec![scope_of(*tab, &lease.id, Scope::Tab)] } else { vec![scope_of(*tab, &lease.id, Scope::Both), scope_of(*tab, &lease.id, Scope::Lease)] };
        for scope in scopes {
            let by_tab = scope["tabId"].is_u64();
            let args = json!({"name": script_name(*tab), "code": script_code(), "matches": ["https://chatgpt.com/*"],
                "runAt": "document_start", "world": "MAIN", "scope": scope, "browserId": browser_id});
            if call_mcp(mcp.clone(), "browser_script_save", args).await.is_ok_and(|reply| accepted(&reply, by_tab)) {
                return true;
            }
        }
        false
    }

    /// The script runs in the loaded document, but the bridge hears it only while the lease it was saved for holds the
    /// tab. Saved again for this lease (or for the tab) it is heard again, without a page load (checked live, 0.8.4).
    async fn keep_network_script_heard(&mut self, ours: bool) {
        let Self::Bezbrowser { mcp, tab, lease, .. } = &*self else { return };
        let saved = call_mcp(mcp.clone(), "browser_script_get", json!({"name": script_name(*tab)})).await.unwrap_or_default();
        // A script of our tab still bound to a lease is saved for the tab, but only while nothing goes on in the page.
        let heard_now = heard(&saved["scope"], &lease.id);
        let rebind = rebind_needed(&saved["scope"], ours) && self.calm().await;
        if (rebind || !heard_now) && !self.install_network_script(ours).await {
            crate::adapters::chatgpt::diag_emit("chatgpt network script armed=false (its events may be lost)");
        }
    }

    /// The lease was lost and taken again in the middle of a connection: a script saved for the old lease is saved for the new
    /// one, or the bridge drops every event of the turn that follows. Asks the page nothing, so a command can wait for it.
    pub(super) async fn rebind_network_script(&mut self) {
        let Self::Bezbrowser { mcp, tab, lease, .. } = &*self else { return };
        let saved = call_mcp(mcp.clone(), "browser_script_get", json!({"name": script_name(*tab)})).await.unwrap_or_default();
        if saved["scope"].is_object() && !heard(&saved["scope"], &lease.id) && !self.install_network_script(false).await {
            crate::adapters::chatgpt::diag_emit("chatgpt network script armed=false after a lost lease (its events may be lost)");
        }
    }

    /// Events after `since` and the next cursor. `None` when the read failed.
    pub(crate) async fn network_events(&mut self, since: u64) -> Option<(Vec<Value>, u64)> {
        let Self::Bezbrowser { mcp, browser_id, tab, .. } = self else { return None };
        let args = json!({"script": script_name(*tab), "browserId": browser_id, "tabId": tab,
            "since": since, "waitMs": 0, "limit": EVENT_LIMIT});
        let reply = call_mcp(mcp.clone(), "browser_script_events", args).await.ok()?;
        Some((reply["events"].as_array()?.clone(), reply["next"].as_u64().unwrap_or(since)))
    }

    /// A blank tab of ours: save the script, then enter the chat. The script is in place before the first byte of the
    /// chat loads, so one load is enough (no reload). Fail open: without the script the tab is entered all the same.
    pub(in crate::adapters::browser) async fn enter_with_script(&mut self, url: &str) {
        self.sweep_network_scripts().await;
        let armed = self.install_network_script(true).await;
        self.enter(url).await;
        if !armed {
            crate::adapters::chatgpt::diag_emit("chatgpt network script armed=false (the tab is entered without it)");
        }
    }

    pub(super) async fn enter(&mut self, url: &str) {
        let _ = self.evaluate(&format!("location.assign({}), 0", serde_json::Value::String(url.to_owned()))).await;
    }

    /// Say in the log whether the script runs in the document that is loaded now.
    pub(in crate::adapters::browser) async fn report_network_script(&mut self) {
        let origin_ms = self.document_start_ms().await;
        let ready = self.network_script_ready(origin_ms).await;
        crate::adapters::chatgpt::diag_emit(&format!("chatgpt network script ready={ready}"));
    }

    /// Whether nothing is going on in the page (see `CALM_JS`): it may be loaded again.
    pub(crate) async fn calm(&mut self) -> bool {
        let expression = format!("({}) && ({CALM_JS})", crate::adapters::chatgpt::reload::page_clear_js());
        self.evaluate(&expression).await.ok().and_then(|value| value.as_bool()).unwrap_or(false)
    }

    /// Whether the page writes no answer and its box is empty; a prompt may be without its final answer.
    pub(crate) async fn idle(&mut self) -> bool {
        self.evaluate(&crate::adapters::chatgpt::reload::page_clear_js()).await.ok().and_then(|value| value.as_bool()).unwrap_or(false)
    }

    /// When the loaded document began (epoch ms); 0 when the page cannot say.
    async fn document_start_ms(&mut self) -> u64 {
        self.evaluate("Math.round(performance.timeOrigin)").await.ok().and_then(|value| value.as_u64().or_else(|| value.as_f64().map(|ms| ms as u64))).unwrap_or(0)
    }

    /// A tab that was loaded before its script (a tab of the runner that lives for days): when the script did not run in
    /// the document that is loaded now, save it and load the chat once more, so that it runs in front of the page's own
    /// code. Only when nothing is happening in the tab (no running turn, no draft, every prompt answered) and not again
    /// within `RELOAD_AGAIN_MS`: a reload is a request of ours to the site. Fail open: the send goes on either way.
    pub(in crate::adapters::browser) async fn ensure_network_script(&mut self, origin: &str, ours: bool) {
        use std::{collections::HashMap, sync::{Mutex, OnceLock}, time::Instant};
        static RELOADED: OnceLock<Mutex<HashMap<(String, u64), Instant>>> = OnceLock::new();
        let Self::Bezbrowser { browser_id, tab, .. } = &*self else { return };
        let key = (browser_id.clone(), *tab);
        // Scripts of tabs that are gone: a claim of an existing tab is the usual moment, a new tab is rare (one sweep a quarter of an hour).
        self.sweep_network_scripts().await;
        let started = self.document_start_ms().await;
        let for_send = super::SENDING.try_with(|sending| *sending).unwrap_or(false);
        let state = self.network_script_state(started).await;
        if keeps_script(state, for_send) {
            self.keep_network_script_heard(ours).await;
            return;
        }
        let calm = self.calm().await;
        let ago = RELOADED.get_or_init(Default::default).lock().ok().and_then(|map| map.get(&key).map(|at| at.elapsed().as_millis() as u64));
        if !needs_reload(false, calm, ago) {
            crate::adapters::chatgpt::diag_emit(&format!("chatgpt network script ready=false (not reloaded: calm={calm} reloaded_ms_ago={ago:?})"));
            // The old copy is in the document: it cannot be replaced now, but its scope is checked and saved again all the same.
            if heard_anyway(state) {
                self.keep_network_script_heard(ours).await;
            }
            return;
        }
        if let Ok(mut map) = RELOADED.get_or_init(Default::default).lock() {
            map.insert(key, Instant::now());
        }
        if !self.install_network_script(ours).await {
            crate::adapters::chatgpt::diag_emit("chatgpt network script armed=false (not reloaded)");
            return;
        }
        let _ = self.evaluate("window.__herderBoot = true").await;
        if !self.reload_guarded("script version").await {
            crate::adapters::chatgpt::diag_emit("chatgpt network script not loaded in: the page is busy, has a draft, or its state is uncertain");
            return;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        while std::time::Instant::now() < deadline {
            // `false` only while the old document is still there.
            match self.evaluate("typeof window.__herderBoot === 'undefined'").await {
                Ok(done) if done.as_bool() != Some(false) => break,
                _ => tokio::time::sleep(std::time::Duration::from_millis(250)).await,
            }
        }
        let _ = self.wait_for_origin(origin).await;
        self.wait_for_root().await;
        self.report_network_script().await;
    }

    /// Whether the script of this tab announced itself (`ready`) since `since_ms`. The record of the script is not
    /// proof: only the event says that the script ran in the document that is loaded now.
    async fn network_script_state(&mut self, since_ms: u64) -> ScriptState {
        match self.network_events(0).await {
            Some((events, _)) => script_state(&events, since_ms, &script_version()),
            None => ScriptState::Missing,
        }
    }

    pub(in crate::adapters::browser) async fn network_script_ready(&mut self, since_ms: u64) -> bool {
        match self.network_events(0).await {
            Some((events, _)) => ready_since(&events, since_ms),
            None => false,
        }
    }

    /// Schedule a reload only if the document itself confirms no draft or active answer stream.
    /// A definite refusal does nothing; an uncertain scheduling receipt is reconciled by the caller,
    /// as before (the reload can destroy the evaluation context), never by repeating the reload here.
    pub(crate) async fn reload_guarded(&mut self, why: &'static str) -> bool {
        use crate::adapters::chatgpt::reload;
        let open = self.evaluate(reload::STREAMS_JS).await.ok().and_then(|value| value.as_u64());
        if !reload::allowed(open) {
            crate::adapters::chatgpt::diag_emit(&format!("chatgpt page not loaded again ({why}): active answer stream"));
            return false;
        }
        let expression = reload::reload_js();
        match self.evaluate(&expression).await.ok().and_then(|value| value.as_bool()) {
            Some(false) => {
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt page not loaded again ({why}): draft, stream or uncertain page"));
                false
            }
            Some(true) => {
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt page reload scheduled ({why}) streams={open:?}"));
                true
            }
            None => {
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt page reload outcome unknown ({why}): wait for the document"));
                true
            }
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
        let gone = orphaned(&scripts, &live, browser_id, now_ms);
        if !gone.is_empty() { crate::adapters::chatgpt::diag_emit(&format!("chatgpt scripts of closed tabs deleted: {}", gone.len())); }
        // At most a few dozen a sweep: every delete is synced to the browsers, and a send waits for this.
        for name in gone.into_iter().take(40) {
            let _ = call_mcp(mcp.clone(), "browser_script_delete", json!({"name": name})).await;
        }
    }

    /// Drop the saved script of this tab (best effort; it also ends with the lease).
    pub(in crate::adapters::browser) async fn remove_network_script(&mut self) {
        let Self::Bezbrowser { mcp, tab, .. } = self else { return };
        let _ = call_mcp(mcp.clone(), "browser_script_delete", json!({"name": script_name(*tab)})).await;
    }
}

#[cfg(test)]
mod ring_tests;
