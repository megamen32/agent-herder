//! Parent callbacks sent to their exact claude.ai cloud session through the
//! noninteractive Claude CLI. A configured browser route is only a fallback
//! for that exact session.
//!
//! The module is split the functional way: everything that decides *what* to
//! do (route lookup, tab choice, composer state, the key sequence, response
//! parsing) is a pure function over immutable values and is tested directly.
//! The only effect is [`BrowserMcp::call`], one MCP `tools/call`; the HTTP
//! implementation sits at the edge and reads its bearer token from a file at
//! call time, so the token never enters configuration values or logs.
//!
//! Configuration is a JSON file named by `HERDER_BROWSER_CHAT_CONFIG`:
//!
//! ```json
//! {
//!   "endpoint": "https://bezbrowser.example/mcp",
//!   "token_file": "/home/herder/.config/herder/bezbrowser.token",
//!   "stdio_command": null,
//!   "routes": {
//!     "telegram": {
//!       "project": true,
//!       "browser_id": "8aff552f-…",
//!       "url_prefix": "https://claude.ai/code/project/chan_01…",
//!       "composer": "project"
//!     }
//!   }
//! }
//! ```
//!
//! On the browser's own host `stdio_command` can replace `endpoint` and
//! `token_file`: it runs bezbrowser's stdio client (for example
//! `["node", ".../cli.mjs", "stdio", "--config", ".../server.json"]`), which
//! authenticates itself, so Herder holds no browser credential at all.
//!
//! A route key may be an exact claude.ai cloud session or a stable project
//! name. For a project route, Herder discovers an open project tab whose URL
//! contains the exact calling session ID and caches that session-to-project
//! binding beside its dedicated tab state. Browser fallback only accepts an
//! exact route or that validated binding. A legacy `"*"` route is ignored.
use super::claude_web_parent::{ClaudeCliCloudSessionSender, ClaudeWebParent, CloudSessionSender};
use super::completion::ParentSinkError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};

pub const CONFIG_ENV: &str = "HERDER_BROWSER_CHAT_CONFIG";
const WILDCARD: &str = "*";
static WILDCARD_WARNING_EMITTED: AtomicBool = AtomicBool::new(false);
const CLAIM_TTL_MS: u64 = 5 * 60 * 1_000;
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const SENT_POLLS: usize = 10;
const SENT_POLL_INTERVAL: Duration = Duration::from_millis(300);
/// CDP modifier bit for Shift: Shift+Enter starts a new paragraph instead of
/// sending.
const SHIFT: u8 = 8;

// ---------------------------------------------------------------- data

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatRoute {
    /// Enable automatic session discovery for this named project route.
    #[serde(default)]
    pub project: bool,
    pub browser_id: String,
    pub url_prefix: String,
    #[serde(default)]
    pub composer: ComposerTarget,
    #[serde(default)]
    pub composer_label: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComposerTarget {
    #[default]
    Project,
    Thread,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserChatConfig {
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    #[serde(default)]
    pub stdio_command: Option<Vec<String>>,
    #[serde(default = "default_client_id")]
    pub client_id: String,
    /// Where Herder remembers its own tab per route. Defaults to the config
    /// path with `.tabs.json` appended.
    #[serde(default)]
    pub tab_state_file: Option<PathBuf>,
    pub routes: BTreeMap<String, ChatRoute>,
}

fn default_client_id() -> String {
    "herder-callback".into()
}

/// The browser tab a delivery works in, with the lease that fences it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub browser_id: String,
    pub tab_id: u64,
    pub lease_id: String,
}

/// One input action against the leased tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keystroke {
    Type(String),
    NewLine,
    Send,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Composer {
    Missing,
    Empty,
    /// The owner's unsent draft, kept verbatim so it can be put back.
    Busy(String),
}

/// What a delivery does with the composer it found in Herder's own tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    Send,
    /// Lift the owner's draft out, send, then type the draft back.
    PreserveDraft(String),
    Fail(&'static str),
}

/// Herder types only in its own tab. claude.ai keeps one draft per chat, so
/// an owner's draft can show up there too: it is lifted out and put back.
pub fn plan(found: Composer) -> Plan {
    match found {
        Composer::Empty => Plan::Send,
        Composer::Busy(draft) => Plan::PreserveDraft(draft),
        Composer::Missing => Plan::Fail("browser_chat_composer_missing"),
    }
}

// ---------------------------------------------------------------- pure core

pub fn parse_config(raw: &str) -> Result<BrowserChatConfig, String> {
    let config: BrowserChatConfig = serde_json::from_str(raw)
        .map_err(|error| format!("invalid browser chat config: {error}"))?;
    let http = config.endpoint.is_some() && config.token_file.is_some();
    let stdio = config
        .stdio_command
        .as_ref()
        .is_some_and(|command| !command.is_empty());
    if http == stdio || (stdio && (config.endpoint.is_some() || config.token_file.is_some())) {
        return Err("browser chat config needs endpoint with token_file, or stdio_command".into());
    }
    if config.routes.is_empty() {
        return Err("browser chat config has no routes".into());
    }
    if let Some((key, _)) = config.routes.iter().find(|(key, route)| {
        key.is_empty()
            || route.browser_id.is_empty()
            || route.composer_label.as_ref().is_some_and(String::is_empty)
            || !route.url_prefix.starts_with("https://")
    }) {
        return Err(format!("browser chat route {key:?} is incomplete"));
    }
    Ok(config)
}

pub fn route_for<'a>(
    routes: &'a BTreeMap<String, ChatRoute>,
    session: &str,
) -> Option<&'a ChatRoute> {
    routes.get(session)
}

/// Resolve an exact session, a remembered project, or the one project whose
/// open tab URL contains the session. Wildcard routes are never candidates.
pub fn project_route_for<'a>(
    routes: &'a BTreeMap<String, ChatRoute>,
    session: &str,
    remembered: Option<&str>,
    tabs: &BTreeMap<String, Value>,
) -> Result<Option<(&'a str, &'a ChatRoute)>, &'static str> {
    if let Some((key, route)) = routes.get_key_value(session) {
        return Ok(Some((key, route)));
    }
    if let Some((key, route)) = remembered.and_then(|key| routes.get_key_value(key)) {
        return Ok(Some((key, route)));
    }
    discover_project_route(routes, session, tabs)
}

fn discover_project_route<'a>(
    routes: &'a BTreeMap<String, ChatRoute>,
    session: &str,
    tabs: &BTreeMap<String, Value>,
) -> Result<Option<(&'a str, &'a ChatRoute)>, &'static str> {
    let matches = routes
        .iter()
        .filter(|(key, route)| key.as_str() != WILDCARD && route.project)
        .filter(|(_, route)| {
            tabs.get(&route.browser_id)
                .and_then(|value| value["tabs"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|tab| tab["url"].as_str())
                .any(|url| url.starts_with(&route.url_prefix) && url_has_session(url, session))
        })
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [] => Ok(None),
        [(key, route)] => Ok(Some((key.as_str(), *route))),
        _ => Err("browser_chat_ambiguous_route"),
    }
}

fn url_has_session(url: &str, session: &str) -> bool {
    if !session
        .strip_prefix("session_")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
    {
        return false;
    }
    let (path, query) = url
        .split_once('?')
        .map_or((url, ""), |(path, query)| (path, query));
    path.split('/').any(|component| component == session)
        || query.split('&').any(|pair| {
            pair.split_once('=').is_some_and(|(key, value)| {
                matches!(key, "session" | "sessionId" | "thread" | "threadId") && value == session
            })
        })
}

/// CSS selector of the composer the route names. An explicit label keeps old
/// configs working; otherwise known claude.ai labels cover supported locales.
pub fn composer_selector(route: &ChatRoute) -> String {
    let labels: &[&str] = match route.composer_label.as_deref() {
        Some(label) => return composer_label_selector(label),
        None if route.composer == ComposerTarget::Thread => {
            &["Reply to Claude", "Напишите ответ Claude"]
        }
        None => &["Write your prompt to Claude", "Напишите запрос для Claude"],
    };
    labels
        .iter()
        .map(|label| composer_label_selector(label))
        .collect::<Vec<_>>()
        .join(",")
}

fn composer_label_selector(label: &str) -> String {
    let label = label.replace('\\', "\\\\").replace('"', "\\\"");
    format!(r#"[data-testid="code-prompt-input"][aria-label="{label}"]"#)
}

/// Herder's own tab for the route: the remembered tab, while it still shows
/// the route's chat. The owner's tabs are never chosen, even when they show
/// the same chat, and a tab cannot be told apart by its URL: claude.ai
/// rewrites every project URL to the last opened thread.
#[derive(Debug, PartialEq, Eq)]
pub enum TabDecision {
    UseTab(u64),
    ReclaimTab(u64),
    CreateTab,
    Ambiguous(Vec<u64>),
}

pub fn dedicated_tab(tabs: &Value, route: &ChatRoute, remembered: Option<u64>) -> TabDecision {
    let owner = tab_owner(route);
    let matching = tabs["tabs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|tab| {
            tab["url"]
                .as_str()
                .is_some_and(|url| url.starts_with(&route.url_prefix))
        })
        .collect::<Vec<_>>();
    let id = |tab: &Value| tab["tabId"].as_u64().or_else(|| tab["id"].as_u64());
    if let Some(tab) = matching
        .iter()
        .find(|tab| id(tab) == remembered && remembered.is_some())
    {
        let label = tab["owner"].as_str().filter(|owner| !owner.is_empty());
        if label == Some(owner.as_str())
            || (label.is_none() && !tab["leased"].as_bool().unwrap_or(false))
        {
            return TabDecision::UseTab(remembered.unwrap());
        }
    }
    let mut candidates = matching
        .iter()
        .filter(|tab| tab["owner"].as_str() == Some(owner.as_str()))
        .filter_map(|tab| id(tab))
        .collect::<Vec<_>>();
    candidates.sort_unstable();
    candidates.dedup();
    match candidates.as_slice() {
        [] => TabDecision::CreateTab,
        [id] => TabDecision::ReclaimTab(*id),
        _ => TabDecision::Ambiguous(candidates),
    }
}

/// Key of a route's dedicated tab in the tab memory.
pub fn tab_key(route: &ChatRoute) -> String {
    format!("{} {}", route.browser_id, route.url_prefix)
}

pub fn tab_owner(route: &ChatRoute) -> String {
    format!("herder:browser-chat:{}", tab_key(route))
}

fn pick_ambiguous(candidates: &[u64]) -> Option<u64> {
    candidates.iter().copied().min()
}

pub(crate) fn existing_lease_id<'a>(tabs: &'a Value, tab_id: u64, owner: &str) -> Option<&'a str> {
    tabs["leases"].as_array()?.iter().find(|lease| {
        lease["tabId"].as_u64() == Some(tab_id) && lease["owner"].as_str() == Some(owner)
    })?["leaseId"]
        .as_str()
        .filter(|id| !id.is_empty())
}

pub fn lease_from_claim(
    claim: &Value,
    browser_id: &str,
    tab_id: u64,
) -> Result<Lease, ParentSinkError> {
    claim["leaseId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(|lease_id| Lease {
            browser_id: browser_id.into(),
            tab_id,
            lease_id: lease_id.into(),
        })
        .ok_or(ParentSinkError::unknown("browser_chat_claim_failed"))
}

/// Script that reports the composer without changing the page.
pub fn composer_probe(selector: &str) -> String {
    let selector = serde_json::to_string(selector).expect("string");
    format!(
        "(()=>{{const e=document.querySelector({selector});\
         return e?{{found:true,text:e.innerText}}:{{found:false,text:''}}}})()"
    )
}

/// Script that focuses the composer, so key events reach it.
pub fn composer_focus(selector: &str) -> String {
    let selector = serde_json::to_string(selector).expect("string");
    format!(
        "(()=>{{const e=document.querySelector({selector});\
         if(!e)return false;e.focus();return document.activeElement===e}})()"
    )
}

pub fn read_composer(evaluated: &Value) -> Composer {
    let value = &evaluated["result"]["value"];
    match (value["found"].as_bool(), value["text"].as_str()) {
        (Some(true), Some(text)) if text.trim().is_empty() => Composer::Empty,
        (Some(true), Some(text)) => Composer::Busy(text.trim_end().to_owned()),
        (Some(true), None) => Composer::Busy(String::new()),
        _ => Composer::Missing,
    }
}

/// The keys that put `message` into the composer and send it. Line breaks
/// become Shift+Enter, because a bare Enter would send a partial message.
pub fn keystrokes(message: &str) -> Vec<Keystroke> {
    typing(message)
        .into_iter()
        .chain(std::iter::once(Keystroke::Send))
        .collect()
}

/// The keys that put `text` into the composer without sending it.
pub fn typing(text: &str) -> Vec<Keystroke> {
    let lines: Vec<&str> = text.trim_end().split('\n').collect();
    lines
        .iter()
        .enumerate()
        .flat_map(|(index, line)| {
            let line = line.trim_end_matches('\r');
            let text = (!line.is_empty()).then(|| Keystroke::Type(line.to_owned()));
            let newline = (index + 1 < lines.len()).then_some(Keystroke::NewLine);
            text.into_iter().chain(newline)
        })
        .collect()
}

/// The tab and lease that `browser_tabs` create returned:
/// `{tab: {tabId|id}, lease: {leaseId}}`.
pub fn created_lease(created: &Value, browser_id: &str) -> Option<Lease> {
    let tab_id = created["tab"]["tabId"]
        .as_u64()
        .or_else(|| created["tab"]["id"].as_u64())
        .or_else(|| created["lease"]["tabId"].as_u64())?;
    let lease_id = created["lease"]["leaseId"]
        .as_str()
        .filter(|id| !id.is_empty())?;
    Some(Lease {
        browser_id: browser_id.into(),
        tab_id,
        lease_id: lease_id.into(),
    })
}

/// The MCP call for one keystroke. Only the first `Type` names the selector:
/// it focuses the composer, and later input goes to the focused caret.
pub fn keystroke_call(
    lease: &Lease,
    stroke: &Keystroke,
    selector: Option<&str>,
) -> (&'static str, Value) {
    let mut args = lease_args(lease);
    let tool = match stroke {
        Keystroke::Type(text) => {
            args["text"] = json!(text);
            if let Some(selector) = selector {
                args["selector"] = json!(selector);
            }
            "browser_type"
        }
        Keystroke::NewLine | Keystroke::Send => {
            args["key"] = json!("Enter");
            args["code"] = json!("Enter");
            if *stroke == Keystroke::NewLine {
                args["modifiers"] = json!(SHIFT);
            }
            "browser_key"
        }
    };
    (tool, args)
}

pub fn lease_args(lease: &Lease) -> Value {
    json!({"browserId": lease.browser_id, "tabId": lease.tab_id, "leaseId": lease.lease_id})
}

pub fn receipt(session: &str, lease: &Lease) -> Value {
    json!({
        "ok": true,
        "session_id": session,
        "transport": "bezbrowser",
        "browser_id": lease.browser_id,
        "tab_id": lease.tab_id,
    })
}

/// The result of one JSON-RPC `tools/call`, from either a JSON body or a
/// Streamable HTTP event stream.
pub fn parse_tool_response(body: &str) -> Result<Value, ParentSinkError> {
    let message: Value = serde_json::from_str(body.trim()).or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .find(|message| message.get("result").is_some() || message.get("error").is_some())
            .ok_or(ParentSinkError::unknown("browser_chat_invalid_response"))
    })?;
    if let Some(error) = message.get("error") {
        return Err(ParentSinkError {
            code: "browser_chat_rpc_error",
            retry_at: None,
            message: error["message"].as_str().unwrap_or("rpc error").into(),
        });
    }
    let result = &message["result"];
    let content = result
        .get("structuredContent")
        .cloned()
        .or_else(|| {
            result["content"][0]["text"]
                .as_str()
                .and_then(|text| serde_json::from_str(text).ok())
        })
        .unwrap_or(Value::Null);
    if result["isError"] == true || content.get("error").is_some() {
        return Err(ParentSinkError {
            code: "browser_chat_tool_error",
            retry_at: None,
            message: content["error"]["code"]
                .as_str()
                .or_else(|| content["error"]["message"].as_str())
                .unwrap_or("tool error")
                .into(),
        });
    }
    Ok(content)
}

// ---------------------------------------------------------------- effects

/// One MCP `tools/call` against bezbrowser.
pub trait BrowserMcp {
    /// Whether an optional long read may coexist with foreground native calls.
    fn supports_parallel_calls(&self) -> bool {
        true
    }

    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError>;
}

const FRESH_TAB_POLLS: usize = 40;
const FRESH_TAB_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Types `message` into the routed chat and presses Enter, always in
/// Herder's own background tab: the remembered one, or a new inactive tab
/// that stays open for the next delivery. The tab the owner works in is never
/// claimed, typed into or activated. Returns the tab to remember with the
/// outcome, so a failed send does not open another tab next time.
pub fn deliver(
    mcp: &impl BrowserMcp,
    route: &ChatRoute,
    session: &str,
    message: &str,
    remembered: Option<u64>,
    pause: &impl Fn(Duration),
) -> (Option<u64>, Result<Value, ParentSinkError>) {
    let selector = composer_selector(route);
    let lease = match open_own_tab(mcp, route, remembered, &selector, pause) {
        Ok(lease) => lease,
        Err((tab, error)) => return (tab, Err(before_send(error))),
    };
    let outcome = attempt(mcp, &lease, &selector, message, pause);
    let _ = mcp.call("browser_tab_release", lease_args(&lease));
    (
        Some(lease.tab_id),
        outcome.map(|()| receipt(session, &lease)),
    )
}

/// A failure before any keystroke reached the composer: nothing can have been
/// sent, so the outbox may retry it. A failure from the first keystroke on
/// stays unknown, because the message may already be in the chat.
pub fn before_send(error: ParentSinkError) -> ParentSinkError {
    ParentSinkError {
        code: "cloud_sender_unreachable",
        retry_at: None,
        message: format!("{} before send", error.code),
    }
}

type OpenFailure = (Option<u64>, ParentSinkError);

fn open_own_tab(
    mcp: &impl BrowserMcp,
    route: &ChatRoute,
    remembered: Option<u64>,
    selector: &str,
    pause: &impl Fn(Duration),
) -> Result<Lease, OpenFailure> {
    let tabs = mcp
        .call(
            "browser_tabs",
            json!({"action": "list", "browserId": route.browser_id}),
        )
        .map_err(|error| (remembered, error))?;
    let decision = dedicated_tab(&tabs, route, remembered);
    let chosen = match decision {
        TabDecision::UseTab(id) | TabDecision::ReclaimTab(id) => Some(id),
        TabDecision::Ambiguous(ids) => {
            eprintln!("herder: multiple owned browser chat tabs {ids:?}; using lowest id");
            pick_ambiguous(&ids)
        }
        TabDecision::CreateTab => None,
    };
    if let Some(tab_id) = chosen {
        let owner = tab_owner(route);
        let mut args = json!({"browserId": route.browser_id, "tabId": tab_id,
                       "owner": owner, "ttlMs": CLAIM_TTL_MS});
        if let Some(lease_id) = existing_lease_id(&tabs, tab_id, &owner) {
            args["leaseId"] = json!(lease_id);
        }
        let claim = mcp
            .call("browser_tab_claim", args)
            .map_err(|error| (Some(tab_id), error))?;
        let lease = lease_from_claim(&claim, &route.browser_id, tab_id)
            .map_err(|error| (Some(tab_id), error))?;
        // Chrome may have discarded or be reloading a background tab.
        return match wait_for_composer(mcp, &lease, selector, pause) {
            Ok(()) => Ok(lease),
            Err(error) => {
                let _ = mcp.call("browser_tab_release", lease_args(&lease));
                Err((Some(tab_id), error))
            }
        };
    }
    let created = mcp
        .call(
            "browser_tabs",
            json!({"action": "create", "browserId": route.browser_id, "url": route.url_prefix,
                   "active": false, "owner": tab_owner(route), "ttlMs": CLAIM_TTL_MS}),
        )
        .map_err(|error| (None, error))?;
    let lease = created_lease(&created, &route.browser_id).ok_or((
        None,
        ParentSinkError::unknown("browser_chat_tab_create_failed"),
    ))?;
    match wait_for_composer(mcp, &lease, selector, pause) {
        Ok(()) => Ok(lease),
        Err(error) => {
            let _ = mcp.call("browser_tab_release", lease_args(&lease));
            Err((Some(lease.tab_id), error))
        }
    }
}

fn probe(
    mcp: &impl BrowserMcp,
    lease: &Lease,
    selector: &str,
) -> Result<Composer, ParentSinkError> {
    let mut args = lease_args(lease);
    args["expression"] = json!(composer_probe(selector));
    mcp.call("browser_evaluate", args)
        .map(|value| read_composer(&value))
}

fn wait_for_composer(
    mcp: &impl BrowserMcp,
    lease: &Lease,
    selector: &str,
    pause: &impl Fn(Duration),
) -> Result<(), ParentSinkError> {
    for _ in 0..FRESH_TAB_POLLS {
        if probe(mcp, lease, selector)? != Composer::Missing {
            return Ok(());
        }
        pause(FRESH_TAB_POLL_INTERVAL);
    }
    Err(ParentSinkError::unknown("browser_chat_composer_missing"))
}

fn attempt(
    mcp: &impl BrowserMcp,
    lease: &Lease,
    selector: &str,
    message: &str,
    pause: &impl Fn(Duration),
) -> Result<(), ParentSinkError> {
    match plan(probe(mcp, lease, selector).map_err(before_send)?) {
        Plan::Send => send(mcp, lease, selector, message, pause),
        Plan::Fail(code) => Err(before_send(ParentSinkError::unknown(code))),
        Plan::PreserveDraft(draft) => {
            let mut clear = lease_args(lease);
            clear["selector"] = json!(selector);
            clear["text"] = json!("");
            clear["clear"] = json!(true);
            mcp.call("browser_type", clear).map_err(before_send)?;
            if probe(mcp, lease, selector).map_err(before_send)? != Composer::Empty {
                return Err(before_send(ParentSinkError::unknown(
                    "browser_chat_composer_busy",
                )));
            }
            let sent = send(mcp, lease, selector, message, pause);
            // The draft goes back even when the send is unconfirmed.
            press(mcp, lease, selector, &typing(&draft))?;
            sent
        }
    }
}

fn press(
    mcp: &impl BrowserMcp,
    lease: &Lease,
    selector: &str,
    strokes: &[Keystroke],
) -> Result<(), ParentSinkError> {
    let mut selector_used = false;
    for stroke in strokes {
        if *stroke == Keystroke::Send {
            let mut args = lease_args(lease);
            args["expression"] = json!(composer_focus(selector));
            mcp.call("browser_evaluate", args)?;
        }
        let first_type = matches!(stroke, Keystroke::Type(_)) && !selector_used;
        selector_used |= first_type;
        let (tool, args) = keystroke_call(lease, stroke, first_type.then_some(selector));
        mcp.call(tool, args)?;
    }
    Ok(())
}

fn send(
    mcp: &impl BrowserMcp,
    lease: &Lease,
    selector: &str,
    message: &str,
    pause: &impl Fn(Duration),
) -> Result<(), ParentSinkError> {
    press(mcp, lease, selector, &keystrokes(message))?;
    for _ in 0..SENT_POLLS {
        if probe(mcp, lease, selector)? == Composer::Empty {
            return Ok(());
        }
        pause(SENT_POLL_INTERVAL);
    }
    Err(ParentSinkError::unknown("browser_chat_send_unconfirmed"))
}

/// Streamable HTTP client. Each call runs on its own thread and runtime, so
/// it is safe from synchronous code and from inside a Tokio worker alike.
pub struct HttpBrowserMcp {
    pub endpoint: String,
    pub token_file: PathBuf,
    pub client_id: String,
}

fn read_token(path: &Path) -> Result<String, ParentSinkError> {
    std::fs::read_to_string(path)
        .ok()
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
        .ok_or(ParentSinkError::unknown("browser_chat_token_unreadable"))
}

impl BrowserMcp for HttpBrowserMcp {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let token = read_token(&self.token_file)?;
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": tool, "arguments": args}});
        let endpoint = self.endpoint.clone();
        let client_id = self.client_id.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| ParentSinkError::unknown("browser_chat_runtime"))?;
            runtime.block_on(async move {
                let response = reqwest::Client::builder()
                    .timeout(CALL_TIMEOUT)
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?
                    .post(&endpoint)
                    .bearer_auth(token)
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2025-06-18")
                    .header("x-bezbrowser-client-id", &client_id)
                    .header("x-bezbrowser-session-id", &client_id)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?;
                let status = response.status();
                let text = response
                    .text()
                    .await
                    .map_err(|_| ParentSinkError::unknown("browser_chat_transport_unknown"))?;
                if !status.is_success() {
                    return Err(ParentSinkError {
                        code: "browser_chat_http_error",
                        retry_at: None,
                        message: format!("bezbrowser answered HTTP {}", status.as_u16()),
                    });
                }
                parse_tool_response(&text)
            })
        })
        .join()
        .unwrap_or_else(|_| Err(ParentSinkError::unknown("browser_chat_panicked")))
    }
}

/// bezbrowser's own stdio client, one short process per call. The client
/// reads its credential itself; Herder only sees tool results.
pub struct StdioBrowserMcp {
    pub command: Vec<String>,
    pub client_id: String,
}

/// The JSON-RPC lines one stdio call writes: handshake, then the call as id 2.
pub fn stdio_script(tool: &str, args: &Value) -> String {
    [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                          "clientInfo": {"name": "herder", "version": env!("CARGO_PKG_VERSION")}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": tool, "arguments": args}}),
    ]
    .iter()
    .map(|message| format!("{message}\n"))
    .collect()
}

/// The response to the call among the stdio output lines.
pub fn stdio_response(line: &str) -> Option<&str> {
    serde_json::from_str::<Value>(line)
        .ok()
        .filter(|message| message["id"] == 2)
        .map(|_| line)
}

impl BrowserMcp for StdioBrowserMcp {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Command, Stdio};
        let (program, rest) = self
            .command
            .split_first()
            .ok_or(ParentSinkError::unknown("browser_chat_unreachable"))?;
        let mut child = Command::new(program)
            .args(rest)
            .args(["--client-id", &self.client_id])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?;
        // stdin stays open until the answer arrives: closing it ends the client.
        let mut stdin = child.stdin.take().expect("piped stdin");
        stdin
            .write_all(stdio_script(tool, &args).as_bytes())
            .map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?;
        let stdout = child.stdout.take().expect("piped stdout");
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let answer = BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
                .find_map(|line| stdio_response(&line).map(str::to_owned));
            let _ = send.send(answer);
        });
        let answer = receive.recv_timeout(CALL_TIMEOUT);
        drop(stdin);
        let _ = child.kill();
        let _ = child.wait();
        match answer {
            Ok(Some(line)) => parse_tool_response(&line),
            Ok(None) => Err(ParentSinkError::unknown("browser_chat_invalid_response")),
            Err(_) => Err(ParentSinkError::unknown("browser_chat_timeout")),
        }
    }
}

pub enum AnyBrowserMcp {
    Http(HttpBrowserMcp),
    Stdio(StdioBrowserMcp),
}

impl BrowserMcp for AnyBrowserMcp {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        match self {
            Self::Http(mcp) => mcp.call(tool, args),
            Self::Stdio(mcp) => mcp.call(tool, args),
        }
    }
}

pub fn transport(config: BrowserChatConfig) -> BrowserChatSender<AnyBrowserMcp> {
    let mut routes = config.routes;
    if routes.remove(WILDCARD).is_some() && !WILDCARD_WARNING_EMITTED.swap(true, Ordering::Relaxed)
    {
        eprintln!(
            "herder: browser chat wildcard route is deprecated and ignored; configure an exact session or project route"
        );
    }
    let tab_file = config.tab_state_file.clone();
    let mcp = match (config.stdio_command, config.endpoint, config.token_file) {
        (Some(command), _, _) => AnyBrowserMcp::Stdio(StdioBrowserMcp {
            command,
            client_id: config.client_id,
        }),
        (None, endpoint, token_file) => AnyBrowserMcp::Http(HttpBrowserMcp {
            endpoint: endpoint.unwrap_or_default(),
            token_file: token_file.unwrap_or_default(),
            client_id: config.client_id,
        }),
    };
    BrowserChatSender {
        mcp,
        routes,
        tab_file,
    }
}

pub struct BrowserChatSender<M> {
    pub mcp: M,
    pub routes: BTreeMap<String, ChatRoute>,
    /// The tab memory; without it every delivery opens a new tab.
    pub tab_file: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabMemory {
    tab_id: u64,
    owner: String,
    browser_id: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredTab {
    Legacy(u64),
    Record(TabMemory),
}

pub fn parse_tab_memory(raw: &str) -> Result<BTreeMap<String, TabMemory>, serde_json::Error> {
    let entries: BTreeMap<String, StoredTab> = serde_json::from_str(raw)?;
    Ok(entries
        .into_iter()
        .map(|(key, tab)| {
            let tab = match tab {
                StoredTab::Legacy(tab_id) => TabMemory {
                    tab_id,
                    owner: String::new(),
                    browser_id: String::new(),
                },
                StoredTab::Record(tab) => tab,
            };
            (key, tab)
        })
        .collect())
}

fn read_tab_memory(path: &Path) -> BTreeMap<String, TabMemory> {
    let result = std::fs::read_to_string(path)
        .map_err(|error| error.to_string())
        .and_then(|raw| parse_tab_memory(&raw).map_err(|error| error.to_string()));
    match result {
        Ok(memory) => memory,
        Err(_) if !path.exists() => BTreeMap::new(),
        Err(error) => {
            eprintln!(
                "herder: browser chat tab memory {} unreadable: {error}",
                path.display()
            );
            let mut bad = path.as_os_str().to_owned();
            bad.push(".bad");
            if let Err(error) = std::fs::copy(path, PathBuf::from(bad)) {
                eprintln!(
                    "herder: browser chat tab memory {} backup failed: {error}",
                    path.display()
                );
            }
            BTreeMap::new()
        }
    }
}

fn tab_memory_lock_path(path: &Path) -> PathBuf {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    lock.into()
}

fn with_tab_memory_lock<T>(
    path: &Path,
    update: impl FnOnce(&mut BTreeMap<String, TabMemory>) -> T,
) -> Option<T> {
    let lock_path = tab_memory_lock_path(path);
    let _guard = match crate::process::storage::lock(&lock_path, true) {
        Ok(Some(guard)) => guard,
        Ok(None) => return None,
        Err(error) => {
            eprintln!(
                "herder: browser chat tab memory lock {} unavailable: {error}",
                lock_path.display()
            );
            return None;
        }
    };
    let mut memory = read_tab_memory(path);
    Some(update(&mut memory))
}

static TAB_WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn write_tab_memory(path: &Path, memory: &BTreeMap<String, TabMemory>) {
    if path.exists()
        && std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| parse_tab_memory(&raw).ok())
            .is_none()
    {
        let mut bad = path.as_os_str().to_owned();
        bad.push(".bad");
        if let Err(error) = std::fs::copy(path, PathBuf::from(bad)) {
            eprintln!(
                "herder: browser chat tab memory {} not saved: backup failed: {error}",
                path.display()
            );
            return;
        }
    }
    let staged = path.with_extension(format!(
        "{}.{}.{}.tmp",
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("tabs"),
        std::process::id(),
        TAB_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let written = serde_json::to_vec(memory)
        .ok()
        .and_then(|bytes| std::fs::write(&staged, bytes).ok())
        .and_then(|()| std::fs::rename(&staged, path).ok());
    if written.is_none() {
        eprintln!(
            "herder: browser chat tab memory {} not saved",
            path.display()
        );
    }
}

fn remembered_tab(path: &Path, key: &str, route: &ChatRoute) -> Option<u64> {
    with_tab_memory_lock(path, |memory| {
        memory
            .get(key)
            .filter(|tab| memory_matches_route(tab, route))
            .map(|tab| tab.tab_id)
    })
    .flatten()
}

fn memory_matches_route(entry: &TabMemory, route: &ChatRoute) -> bool {
    (entry.browser_id.is_empty() || entry.browser_id == route.browser_id)
        && (entry.owner.is_empty() || entry.owner == tab_owner(route))
}

fn remember_tab(path: &Path, key: String, route: &ChatRoute, tab: Option<u64>) {
    let _ = with_tab_memory_lock(path, |memory| {
        match tab {
            Some(tab_id) => memory.insert(
                key,
                TabMemory {
                    tab_id,
                    owner: tab_owner(route),
                    browser_id: route.browser_id.clone(),
                },
            ),
            None => memory.remove(&key),
        };
        write_tab_memory(path, memory);
    });
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RouteBinding {
    route: String,
    browser_id: String,
    url_prefix: String,
}

fn configured_route<'a>(
    routes: &'a BTreeMap<String, ChatRoute>,
    session: &str,
    binding: Option<&RouteBinding>,
) -> Option<(&'a str, &'a ChatRoute)> {
    let exact = routes
        .get_key_value(session)
        .filter(|(key, _)| key.as_str() != WILDCARD);
    exact
        .or_else(|| {
            let binding = binding.filter(|binding| binding.route != WILDCARD)?;
            routes.get_key_value(&binding.route).filter(|(_, route)| {
                route.project
                    && route.browser_id == binding.browser_id
                    && route.url_prefix == binding.url_prefix
            })
        })
        .map(|(key, route)| (key.as_str(), route))
}

fn has_discoverable_project_route(routes: &BTreeMap<String, ChatRoute>) -> bool {
    routes
        .iter()
        .any(|(key, route)| key.as_str() != WILDCARD && route.project)
}

fn remembered_route(path: &Path, session: &str) -> Option<RouteBinding> {
    read_route_memory_from(&route_memory_path(path)).remove(session)
}

fn remember_route(
    path: &Path,
    session: &str,
    key: &str,
    route: &ChatRoute,
) -> Result<(), ParentSinkError> {
    let path = route_memory_path(path);
    let Ok(Some(_guard)) = crate::process::storage::lock(&tab_memory_lock_path(&path), true) else {
        return Err(ParentSinkError::unknown(
            "browser_chat_route_memory_lock_failed",
        ));
    };
    let mut memory = read_route_memory_from(&path);
    memory.insert(
        session.to_owned(),
        RouteBinding {
            route: key.to_owned(),
            browser_id: route.browser_id.clone(),
            url_prefix: route.url_prefix.clone(),
        },
    );
    let staged = path.with_extension(format!(
        "routes.{}.{}.tmp",
        std::process::id(),
        TAB_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let save_error = || ParentSinkError::unknown("browser_chat_route_memory_write_failed");
    let bytes = serde_json::to_vec(&memory).map_err(|_| save_error())?;
    if let Err(error) =
        std::fs::write(&staged, bytes).and_then(|()| std::fs::rename(&staged, &path))
    {
        let _ = std::fs::remove_file(staged);
        return Err(ParentSinkError {
            message: format!(
                "cannot save browser chat route memory {}: {error}",
                path.display()
            ),
            ..save_error()
        });
    }
    Ok(())
}

fn read_route_memory_from(path: &Path) -> BTreeMap<String, RouteBinding> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn route_memory_path(path: &Path) -> PathBuf {
    let mut routes = path.as_os_str().to_owned();
    routes.push(".routes.json");
    routes.into()
}

impl<M: BrowserMcp> BrowserChatSender<M> {
    pub fn serves(&self, session: &str) -> bool {
        self.callback_route(session).is_some()
    }

    fn callback_route(&self, session: &str) -> Option<(&str, &ChatRoute)> {
        configured_route(&self.routes, session, None).or_else(|| {
            let binding = remembered_route(self.tab_file.as_deref()?, session);
            configured_route(&self.routes, session, binding.as_ref())
        })
    }

    /// Discover and persist a project binding without opening a tab or sending a message.
    pub fn bootstrap_project_binding(&self, session: &str) -> Result<&str, ParentSinkError> {
        self.discover_binding(session)?
            .map(|(key, _)| key)
            .ok_or_else(|| before_send(ParentSinkError::unknown("browser_chat_no_route")))
    }

    fn discover_binding(
        &self,
        session: &str,
    ) -> Result<Option<(&str, &ChatRoute)>, ParentSinkError> {
        if !has_discoverable_project_route(&self.routes) {
            return Ok(None);
        }
        let path = self
            .tab_file
            .as_deref()
            .ok_or_else(|| ParentSinkError::unknown("browser_chat_tab_state_required"))?;
        let discovered = self.discover_route(session)?;
        if let Some((key, route)) = discovered {
            remember_route(path, session, key, route)?;
        }
        Ok(discovered)
    }

    fn resolve_route(&self, session: &str) -> Result<(&str, &ChatRoute), ParentSinkError> {
        if let Some(route) = self.callback_route(session) {
            return Ok(route);
        }
        let (key, route) = self
            .discover_route(session)
            .and_then(|route| {
                route.ok_or_else(|| ParentSinkError::unknown("browser_chat_no_route"))
            })
            .map_err(before_send)?;
        if let Some(path) = &self.tab_file
            && let Err(error) = remember_route(path, session, key, route)
        {
            eprintln!("herder: {}", error.message);
        }
        Ok((key, route))
    }

    fn discover_route(&self, session: &str) -> Result<Option<(&str, &ChatRoute)>, ParentSinkError> {
        let mut tabs = BTreeMap::new();
        for route in self
            .routes
            .iter()
            .filter(|(key, route)| key.as_str() != WILDCARD && route.project)
            .map(|(_, route)| route)
        {
            if !tabs.contains_key(&route.browser_id) {
                tabs.insert(
                    route.browser_id.clone(),
                    self.mcp.call(
                        "browser_tabs",
                        json!({"action": "list", "browserId": route.browser_id}),
                    )?,
                );
            }
        }
        discover_project_route(&self.routes, session, &tabs).map_err(ParentSinkError::unknown)
    }

    fn send_via_route(
        &self,
        route: &ChatRoute,
        session: &str,
        message: &str,
    ) -> Result<Value, ParentSinkError> {
        let key = tab_key(route);
        let remembered = self
            .tab_file
            .as_deref()
            .and_then(|path| remembered_tab(path, &key, route));
        let (tab, outcome) = deliver(
            &self.mcp,
            route,
            session,
            message,
            remembered,
            &std::thread::sleep,
        );
        if let (Some(path), Some(tab)) = (&self.tab_file, tab) {
            remember_tab(path, key, route, Some(tab));
        }
        outcome
    }
}

impl<M: BrowserMcp> CloudSessionSender for BrowserChatSender<M> {
    fn send_message(
        &self,
        session: &str,
        message: &str,
        _input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        let (_, route) = self.resolve_route(session)?;
        self.send_via_route(route, session, message)
    }
}

fn cli_allows_browser_fallback(result: &Result<Value, ParentSinkError>) -> bool {
    matches!(
        result,
        Err(error) if matches!(error.code, "cloud_session_not_found" | "cloud_sender_unreachable")
    )
}

fn callback_fallback<'a>(
    result: &Result<Value, ParentSinkError>,
    route: Option<&'a ChatRoute>,
) -> Option<&'a ChatRoute> {
    route.filter(|_| cli_allows_browser_fallback(result))
}

/// The cloud callback sender every call site uses: the Claude CLI first, with
/// browser chat only as a fallback for the same exact session.
pub struct CloudCallbackSender<M: BrowserMcp = AnyBrowserMcp> {
    pub browser: Option<BrowserChatSender<M>>,
    pub cli: ClaudeCliCloudSessionSender,
}

impl Default for CloudCallbackSender<AnyBrowserMcp> {
    fn default() -> Self {
        let browser = std::env::var_os(CONFIG_ENV)
            .map(PathBuf::from)
            .and_then(|path| std::fs::read_to_string(&path).ok().map(|raw| (path, raw)))
            .and_then(|(path, raw)| match parse_config(&raw) {
                Ok(config) => Some(BrowserChatConfig {
                    tab_state_file: config.tab_state_file.clone().or_else(|| {
                        let mut file = path.into_os_string();
                        file.push(".tabs.json");
                        Some(file.into())
                    }),
                    ..config
                }),
                Err(error) => {
                    eprintln!("herder: {error}; browser chat callbacks are off");
                    None
                }
            })
            .map(transport);
        Self {
            browser,
            cli: ClaudeCliCloudSessionSender::default(),
        }
    }
}

impl<M: BrowserMcp> CloudSessionSender for CloudCallbackSender<M> {
    fn send_message(
        &self,
        session: &str,
        message: &str,
        input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        self.send_cli_first(session, message, input_id)
    }
}

impl<M: BrowserMcp> CloudCallbackSender<M> {
    fn send_cli_first(
        &self,
        session: &str,
        message: &str,
        input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        let result = self.cli.send_message(session, message, input_id);
        if let Some(browser) = &self.browser
            && cli_allows_browser_fallback(&result)
        {
            let configured = browser.callback_route(session);
            let observed_route = match configured {
                None if browser.tab_file.is_some() => {
                    browser.discover_binding(session).map_err(before_send)?
                }
                route => route,
            }
            .map(|(_, route)| route);
            if let Some(route) = callback_fallback(&result, observed_route) {
                return browser.send_via_route(route, session, message);
            }
        }
        result
    }

    /// Explicit delivery uses the same CLI-first policy as callbacks.
    pub fn send_explicit(
        &self,
        session: &str,
        message: &str,
        input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        (ClaudeWebParent {
            session_id: session,
            sender: self,
        })
        .send_message(message, input_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::{Arc, Barrier, Mutex};

    fn route() -> ChatRoute {
        ChatRoute {
            project: false,
            browser_id: "browser".into(),
            url_prefix: "https://claude.ai/code/project/chan_1".into(),
            composer: ComposerTarget::Project,
            composer_label: Some("Write your prompt to Claude".into()),
        }
    }

    #[test]
    fn callback_fallback_requires_an_allowed_cli_error_and_a_route() {
        let route = route();
        for (code, allowed) in [
            (None, false),
            (Some("cloud_session_not_found"), true),
            (Some("cloud_sender_unreachable"), true),
            (Some("cloud_send_timeout"), false),
            (Some("cloud_send_failed"), false),
            (Some("cloud_send_invalid_receipt"), false),
            (Some("cloud_send_unconfirmed"), false),
            (Some("invalid_cloud_session"), false),
        ] {
            let result = code.map_or(Ok(json!({"ok":true})), |code| {
                Err(ParentSinkError::unknown(code))
            });
            assert_eq!(cli_allows_browser_fallback(&result), allowed, "{code:?}");
            for observed in [None, Some(&route)] {
                assert_eq!(
                    callback_fallback(&result, observed),
                    observed.filter(|_| allowed)
                );
            }
        }
    }

    #[test]
    fn configured_route_requires_a_matching_project_binding_without_an_exact_route() {
        let project = ChatRoute {
            project: true,
            ..route()
        };
        let routes = BTreeMap::from([
            ("telegram".into(), project.clone()),
            ("session_exact".into(), route()),
            ("disabled".into(), route()),
            (WILDCARD.into(), project.clone()),
        ]);
        assert!(has_discoverable_project_route(&routes));
        assert!(!has_discoverable_project_route(&BTreeMap::from([(
            WILDCARD.into(),
            project.clone()
        )])));
        let binding = RouteBinding {
            route: "telegram".into(),
            browser_id: project.browser_id,
            url_prefix: project.url_prefix,
        };
        let wrong_browser = RouteBinding {
            browser_id: "other-browser".into(),
            ..binding.clone()
        };
        let wrong_url = RouteBinding {
            url_prefix: "https://claude.ai/other".into(),
            ..binding.clone()
        };
        let missing = RouteBinding {
            route: "missing".into(),
            ..binding.clone()
        };
        let disabled = RouteBinding {
            route: "disabled".into(),
            ..binding.clone()
        };
        let wildcard = RouteBinding {
            route: WILDCARD.into(),
            ..binding.clone()
        };
        for (session, observed, expected) in [
            ("session_exact", Some(&wrong_browser), Some("session_exact")),
            ("session_target", None, None),
            ("session_target", Some(&binding), Some("telegram")),
            ("session_target", Some(&wrong_browser), None),
            ("session_target", Some(&wrong_url), None),
            ("session_target", Some(&missing), None),
            ("session_target", Some(&disabled), None),
            ("session_target", Some(&wildcard), None),
            (WILDCARD, None, None),
        ] {
            assert_eq!(
                configured_route(&routes, session, observed).map(|(key, _)| key),
                expected,
                "{session}: {observed:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn explicit_delivery_uses_cli_and_preserves_not_found() {
        use std::os::unix::fs::PermissionsExt;
        let script =
            std::env::temp_dir().join(format!("herder-explicit-cloud-{}", std::process::id()));
        std::fs::write(
            &script,
            "#!/bin/sh\nif [ \"$3\" = \"session_missing\" ]; then printf '%s' '{\"ok\":false,\"session_id\":\"session_missing\",\"error\":\"Request not allowed\"}'; exit 1; fi\nprintf '%s' '{\"ok\":true,\"session_id\":\"session_target\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sender = CloudCallbackSender::<AnyBrowserMcp> {
            browser: None,
            cli: ClaudeCliCloudSessionSender {
                executable: script.to_string_lossy().into_owned(),
                config_dir: std::env::temp_dir(),
            },
        };
        assert_eq!(
            sender
                .send_explicit("session_target", "hello", "key")
                .unwrap()["ok"],
            true
        );
        assert_eq!(
            sender
                .send_explicit("session_missing", "hello", "key")
                .unwrap_err()
                .code,
            "cloud_session_not_found"
        );
        std::fs::remove_file(script).unwrap();
    }

    #[cfg(unix)]
    fn callback_cli(found: bool, name: &str) -> ClaudeCliCloudSessionSender {
        use std::os::unix::fs::PermissionsExt;
        let script = std::env::temp_dir().join(format!(
            "herder-callback-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let response = if found {
            r#"printf '%s' '{"ok":true,"session_id":"session_target"}'"#
        } else {
            r#"printf '%s' '{"ok":false,"session_id":"session_target","error":"Request not allowed"}'; exit 1"#
        };
        std::fs::write(&script, format!("#!/bin/sh\n{response}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        ClaudeCliCloudSessionSender {
            executable: script.to_string_lossy().into_owned(),
            config_dir: std::env::temp_dir(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn callback_cli_success_never_touches_the_browser() {
        let sender = CloudCallbackSender {
            browser: Some(BrowserChatSender {
                mcp: Fake::fresh(vec![""]),
                routes: BTreeMap::from([("session_target".to_owned(), route())]),
                tab_file: None,
            }),
            cli: callback_cli(true, "success"),
        };
        assert_eq!(
            sender
                .send_message("session_target", "hello", "key")
                .unwrap()["ok"],
            true
        );
        assert!(sender.browser.as_ref().unwrap().mcp.tools().is_empty());
        std::fs::remove_file(&sender.cli.executable).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn callback_not_found_uses_an_exact_browser_route() {
        let sender = CloudCallbackSender {
            browser: Some(BrowserChatSender {
                mcp: Fake::fresh(vec![""]),
                routes: BTreeMap::from([("session_target".to_owned(), route())]),
                tab_file: None,
            }),
            cli: callback_cli(false, "exact-fallback"),
        };
        sender
            .send_message("session_target", "hello", "key")
            .unwrap();
        assert!(!sender.browser.as_ref().unwrap().mcp.tools().is_empty());
        std::fs::remove_file(&sender.cli.executable).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn callback_not_found_uses_an_explicitly_bootstrapped_project_binding() {
        let dir = tempfile::tempdir().unwrap();
        let tabs = dir.path().join("tabs.json");
        let project = ChatRoute {
            project: true,
            ..route()
        };
        let mut sender = CloudCallbackSender {
            browser: Some(BrowserChatSender {
                mcp: Fake::fresh(vec![""]),
                routes: BTreeMap::from([("telegram".to_owned(), project)]),
                tab_file: Some(tabs.clone()),
            }),
            cli: callback_cli(false, "project-fallback"),
        };
        let browser = sender.browser.as_mut().unwrap();
        assert!(!browser.serves("session_target"));
        assert!(!route_memory_path(&tabs).exists());
        browser.mcp.owner_tab_url = "https://claude.ai/code/project/chan_1/chat/session_target";
        assert_eq!(
            browser.bootstrap_project_binding("session_target").unwrap(),
            "telegram"
        );
        assert_eq!(browser.mcp.tools(), ["browser_tabs"]);
        assert!(browser.serves("session_target"));
        // A stored binding works after the discovery tab is gone.
        browser.mcp.owner_tab_url = "https://claude.ai/code/project/chan_1";
        sender
            .send_message("session_target", "hello", "key")
            .unwrap();
        let browser = sender.browser.as_ref().unwrap();
        assert!(
            browser
                .mcp
                .tools()
                .iter()
                .any(|tool| tool == "browser_type")
        );
        std::fs::remove_file(&sender.cli.executable).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn callback_discovers_only_an_exact_project_session_and_requires_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let tabs = dir.path().join("tabs.json");
        let sidecar = route_memory_path(&tabs);
        let project = ChatRoute {
            project: true,
            ..route()
        };
        let mut sender = CloudCallbackSender {
            browser: Some(BrowserChatSender {
                mcp: Fake {
                    owner_tab_url: "https://claude.ai/code/project/chan_1/chat/session_targetExtra",
                    ..Fake::fresh(vec![""])
                },
                routes: BTreeMap::from([("telegram".to_owned(), project)]),
                tab_file: Some(tabs.clone()),
            }),
            cli: callback_cli(false, "auto-bootstrap"),
        };
        let send = |sender: &CloudCallbackSender<Fake>| {
            sender.send_message("session_target", "hello", "key")
        };
        assert_eq!(send(&sender).unwrap_err().code, "cloud_session_not_found");
        assert!(!sidecar.exists());
        assert_eq!(
            sender.browser.as_ref().unwrap().mcp.tools(),
            ["browser_tabs"]
        );

        sender.browser.as_mut().unwrap().mcp.owner_tab_url =
            "https://claude.ai/code/project/chan_1/chat/session_target";
        // A directory at the sidecar path forces the atomic rename to fail.
        std::fs::create_dir(&sidecar).unwrap();
        let error = send(&sender).unwrap_err();
        assert_eq!(error.code, "cloud_sender_unreachable");
        assert!(
            error
                .message
                .contains("browser_chat_route_memory_write_failed")
        );
        assert_eq!(
            sender.browser.as_ref().unwrap().mcp.tools(),
            ["browser_tabs", "browser_tabs"]
        );

        std::fs::remove_dir(&sidecar).unwrap();
        send(&sender).unwrap();
        assert_eq!(
            remembered_route(&tabs, "session_target").unwrap().route,
            "telegram"
        );
        assert!(
            sender
                .browser
                .as_ref()
                .unwrap()
                .mcp
                .tools()
                .iter()
                .any(|tool| tool == "browser_type")
        );
        std::fs::remove_file(&sender.cli.executable).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn callback_not_found_with_only_wildcard_fails_without_browser_delivery() {
        let sender = CloudCallbackSender {
            browser: Some(BrowserChatSender {
                mcp: Fake::fresh(vec![""]),
                routes: BTreeMap::from([(WILDCARD.to_owned(), route())]),
                tab_file: None,
            }),
            cli: callback_cli(false, "wildcard"),
        };
        assert_eq!(
            sender
                .send_message("session_target", "hello", "key")
                .unwrap_err()
                .code,
            "cloud_session_not_found"
        );
        assert!(sender.browser.as_ref().unwrap().mcp.tools().is_empty());
        std::fs::remove_file(&sender.cli.executable).unwrap();
    }

    #[test]
    fn wildcard_is_ignored_when_the_browser_transport_is_built() {
        let config = parse_config(
            r#"{"endpoint":"https://b/mcp","token_file":"/t","routes":{"*":{"browser_id":"b","url_prefix":"https://claude.ai/x"}}}"#,
        )
        .unwrap();
        assert!(transport(config).routes.is_empty());
    }

    #[test]
    fn config_requires_complete_https_routes() {
        let ok = r#"{"endpoint":"https://b/mcp","token_file":"/t","routes":{"*":
            {"browser_id":"b","url_prefix":"https://claude.ai/x","composer_label":"L"}}}"#;
        let config = parse_config(ok).unwrap();
        assert_eq!(config.client_id, "herder-callback");
        assert_eq!(config.routes["*"].composer, ComposerTarget::Project);
        assert!(parse_config(&ok.replace("https://claude", "http://claude")).is_err());
        assert!(parse_config(r#"{"endpoint":"e","token_file":"/t","routes":{}}"#).is_err());
        assert!(parse_config(&ok.replace("\"L\"", "\"L\",\"extra\":1")).is_err());
        let stdio = ok.replace(
            r#""endpoint":"https://b/mcp","token_file":"/t""#,
            r#""stdio_command":["node","cli.mjs"]"#,
        );
        assert!(matches!(
            transport(parse_config(&stdio).unwrap()).mcp,
            AnyBrowserMcp::Stdio(_)
        ));
        let both = ok.replace(
            r#""token_file":"/t""#,
            r#""token_file":"/t","stdio_command":["x"]"#,
        );
        assert!(parse_config(&both).is_err());
        assert!(parse_config(&ok.replace(r#","token_file":"/t""#, "")).is_err());
    }

    #[test]
    fn wildcard_is_not_a_session_route() {
        let other = ChatRoute {
            composer_label: Some("other".into()),
            ..route()
        };
        let routes = BTreeMap::from([
            ("*".to_owned(), route()),
            ("session_a".to_owned(), other.clone()),
        ]);
        assert_eq!(route_for(&routes, "session_a"), Some(&other));
        assert_eq!(route_for(&routes, "session_b"), None);
        assert_eq!(route_for(&BTreeMap::new(), "session_b"), None);
    }

    #[test]
    fn project_route_is_discovered_from_the_session_tab_without_wildcard_fallback() {
        let tg = ChatRoute {
            project: true,
            url_prefix: "https://claude.ai/code/project/tg".into(),
            ..route()
        };
        let routes = BTreeMap::from([
            ("*".to_owned(), route()),
            ("telegram".to_owned(), tg.clone()),
        ]);
        let tabs = BTreeMap::from([(
            "browser".to_owned(),
            json!({"tabs":[{"url":"https://claude.ai/code/project/tg/chat/session_telegram"}]}),
        )]);
        assert_eq!(
            project_route_for(&routes, "session_telegram", None, &tabs).unwrap(),
            Some(("telegram", &tg))
        );
        assert_eq!(
            project_route_for(&routes, "session_unknown", None, &tabs).unwrap(),
            None
        );
    }

    #[test]
    fn cached_project_route_works_without_open_discovery_tab() {
        let routes = BTreeMap::from([("telegram".to_owned(), route())]);
        assert_eq!(
            project_route_for(
                &routes,
                "session_telegram",
                Some("telegram"),
                &BTreeMap::new()
            )
            .unwrap(),
            Some(("telegram", &route()))
        );
    }

    #[test]
    fn ambiguous_project_tabs_fail_instead_of_using_the_wildcard() {
        let project = ChatRoute {
            project: true,
            ..route()
        };
        let routes = BTreeMap::from([
            ("*".to_owned(), route()),
            ("one".to_owned(), project.clone()),
            ("two".to_owned(), project),
        ]);
        let tabs = BTreeMap::from([(
            "browser".to_owned(),
            json!({"tabs":[{"url":"https://claude.ai/code/project/chan_1/chat/session_x"}]}),
        )]);
        assert_eq!(
            project_route_for(&routes, "session_x", None, &tabs),
            Err("browser_chat_ambiguous_route")
        );
    }

    #[test]
    fn exact_session_routes_are_not_discovery_candidates() {
        let routes = BTreeMap::from([("session_exact".to_owned(), route())]);
        let tabs = BTreeMap::from([(
            "browser".to_owned(),
            json!({"tabs":[{"url":"https://claude.ai/code/project/chan_1/chat/session_other"}]}),
        )]);
        assert_eq!(
            project_route_for(&routes, "session_other", None, &tabs).unwrap(),
            None
        );
    }

    #[test]
    fn discovery_matches_a_complete_valid_session_url_component() {
        assert!(url_has_session(
            "https://claude.ai/code/project/p/chat/session_01AbC",
            "session_01AbC"
        ));
        assert!(!url_has_session(
            "https://claude.ai/code/project/p/chat/session_01AbC-more",
            "session_01AbC"
        ));
        assert!(!url_has_session(
            "https://claude.ai/code/project/p?note=session_01AbC-more",
            "session_01AbC"
        ));
        assert!(!url_has_session(
            "https://claude.ai/code/project/p/chat/not-a-session",
            "not-a-session"
        ));
    }

    #[test]
    fn wildcard_is_never_a_discovery_candidate_even_if_misconfigured() {
        let wildcard = ChatRoute {
            project: true,
            ..route()
        };
        let routes = BTreeMap::from([("*".to_owned(), wildcard.clone())]);
        let tabs = BTreeMap::from([(
            "browser".to_owned(),
            json!({"tabs":[{"url":"https://claude.ai/code/project/chan_1/chat/session_x"}]}),
        )]);
        assert_eq!(
            project_route_for(&routes, "session_x", None, &tabs).unwrap(),
            None
        );
    }

    #[test]
    fn selector_quotes_the_label() {
        let tricky = ChatRoute {
            composer_label: Some(r#"a"b\c"#.into()),
            ..route()
        };
        assert_eq!(
            composer_selector(&tricky),
            r#"[data-testid="code-prompt-input"][aria-label="a\"b\\c"]"#
        );
    }

    #[test]
    fn selector_uses_localized_labels_for_the_composer_target() {
        let project = ChatRoute {
            composer_label: None,
            ..route()
        };
        assert_eq!(
            composer_selector(&project),
            r#"[data-testid="code-prompt-input"][aria-label="Write your prompt to Claude"],[data-testid="code-prompt-input"][aria-label="Напишите запрос для Claude"]"#
        );

        let thread = ChatRoute {
            composer: ComposerTarget::Thread,
            ..project
        };
        assert_eq!(
            composer_selector(&thread),
            r#"[data-testid="code-prompt-input"][aria-label="Reply to Claude"],[data-testid="code-prompt-input"][aria-label="Напишите ответ Claude"]"#
        );
    }

    #[test]
    fn config_parses_thread_composer_without_a_label() {
        let raw = r#"{"endpoint":"https://b/mcp","token_file":"/t","routes":{"*":
            {"browser_id":"b","url_prefix":"https://claude.ai/x","composer":"thread"}}}"#;
        let config = parse_config(raw).unwrap();
        assert_eq!(config.routes["*"].composer, ComposerTarget::Thread);
        assert_eq!(config.routes["*"].composer_label, None);
        assert!(parse_config(&raw.replace("thread", "sidebar")).is_err());
    }

    #[test]
    fn only_the_remembered_tab_is_herders_own() {
        let tabs = json!({"tabs":[
            {"tabId":9,"url":"https://github.com/"},
            {"tabId":8,"url":"https://claude.ai/code/project/chan_1","active":true},
            {"id":5,"url":"https://claude.ai/code/project/chan_1?thread=x"}]});
        assert_eq!(
            dedicated_tab(&tabs, &route(), Some(5)),
            TabDecision::UseTab(5)
        );
        assert_eq!(
            dedicated_tab(&tabs, &route(), None),
            TabDecision::CreateTab,
            "the owner's tab 8 is never picked"
        );
        assert_eq!(
            dedicated_tab(&tabs, &route(), Some(9)),
            TabDecision::CreateTab,
            "navigated away"
        );
        assert_eq!(
            dedicated_tab(&tabs, &route(), Some(3)),
            TabDecision::CreateTab,
            "closed"
        );
        let owner = tab_owner(&route());
        let owned = json!({"tabs":[
            {"tabId":8,"url":route().url_prefix,"leased":true,"owner":"other"},
            {"tabId":5,"url":route().url_prefix,"leased":true,"owner":owner},
            {"tabId":3,"url":route().url_prefix,"leased":true,"owner":owner}
        ]});
        assert_eq!(
            dedicated_tab(&owned, &route(), Some(8)),
            TabDecision::Ambiguous(vec![3, 5])
        );
        assert_eq!(
            dedicated_tab(
                &json!({"tabs":[owned["tabs"][1].clone()]}),
                &route(),
                Some(99)
            ),
            TabDecision::ReclaimTab(5)
        );
        assert_eq!(
            dedicated_tab(
                &json!({"tabs":[owned["tabs"][0].clone()]}),
                &route(),
                Some(8)
            ),
            TabDecision::CreateTab
        );
    }

    #[test]
    fn tab_memory_parses_and_tolerates_garbage() {
        assert_eq!(parse_tab_memory(r#"{"b u":7}"#).unwrap()["b u"].tab_id, 7);
        assert!(parse_tab_memory("not json").is_err());
        assert_eq!(
            tab_key(&route()),
            "browser https://claude.ai/code/project/chan_1"
        );
    }

    #[test]
    fn ambiguous_tab_choice_is_deterministic() {
        for (candidates, expected) in [(vec![], None), (vec![7], Some(7)), (vec![7, 3, 5], Some(3))]
        {
            assert_eq!(pick_ambiguous(&candidates), expected);
        }
    }

    #[test]
    fn tab_memory_route_compatibility() {
        let route = route();
        let owner = tab_owner(&route);
        for (browser_id, entry_owner, expected) in [
            ("", "", true),
            ("browser", "", true),
            (
                "",
                "herder:browser-chat:browser https://claude.ai/code/project/chan_1",
                true,
            ),
            ("other", &owner, false),
            ("browser", "other", false),
        ] {
            let entry = TabMemory {
                tab_id: 1,
                browser_id: browser_id.to_owned(),
                owner: entry_owner.to_owned(),
            };
            assert_eq!(memory_matches_route(&entry, &route), expected);
        }
    }

    #[test]
    fn renewal_uses_only_our_matching_lease() {
        let tabs = json!({"leases":[{"tabId": 3, "owner": "other", "leaseId": "wrong"},
            {"tabId": 3, "owner": "ours", "leaseId": "right"}]});
        assert_eq!(existing_lease_id(&tabs, 3, "ours"), Some("right"));
        assert_eq!(existing_lease_id(&tabs, 4, "ours"), None);
    }

    #[test]
    fn project_bindings_use_a_rollback_safe_sidecar() {
        let dir = std::env::temp_dir().join(format!("herder-route-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tabs = dir.join("tabs.json");
        std::fs::write(&tabs, r#"{"project":7}"#).unwrap();
        remember_route(&tabs, "session_tg", "telegram", &route()).unwrap();
        assert_eq!(
            remembered_route(&tabs, "session_tg").map(|binding| binding.route),
            Some("telegram".into())
        );
        assert_eq!(
            read_tab_memory(&tabs),
            parse_tab_memory(r#"{"project":7}"#).unwrap()
        );
        assert_eq!(route_memory_path(&tabs), dir.join("tabs.json.routes.json"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cached_binding_does_not_survive_a_route_destination_change() {
        let dir = std::env::temp_dir().join(format!("herder-route-change-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tabs = dir.join("tabs.json");
        let old = ChatRoute {
            project: true,
            browser_id: "old-browser".into(),
            ..route()
        };
        remember_route(&tabs, "session_tg", "telegram", &old).unwrap();
        let sender = BrowserChatSender {
            mcp: Fake::new(vec![""]),
            routes: BTreeMap::from([(
                "telegram".to_owned(),
                ChatRoute {
                    project: true,
                    ..route()
                },
            )]),
            tab_file: Some(tabs),
        };
        assert_eq!(
            sender.resolve_route("session_tg").unwrap_err().code,
            "cloud_sender_unreachable"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn composer_state_reads_drafts_as_busy() {
        let state = |value: Value| read_composer(&json!({"result":{"value":value}}));
        assert_eq!(state(json!({"found":true,"text":"\n"})), Composer::Empty);
        assert_eq!(
            state(json!({"found":true,"text":"draft\n"})),
            Composer::Busy("draft".into())
        );
        assert_eq!(state(json!({"found":false,"text":""})), Composer::Missing);
        assert_eq!(read_composer(&json!({})), Composer::Missing);
    }

    #[test]
    fn lines_become_shift_enter_and_the_message_ends_with_one_send() {
        use Keystroke::*;
        assert_eq!(
            keystrokes("done\r\n\nevidence: {}\n"),
            vec![
                Type("done".into()),
                NewLine,
                NewLine,
                Type("evidence: {}".into()),
                Send
            ]
        );
        assert_eq!(keystrokes("one"), vec![Type("one".into()), Send]);
    }

    #[test]
    fn keystroke_calls_carry_the_lease_and_shift_only_for_new_lines() {
        let lease = Lease {
            browser_id: "b".into(),
            tab_id: 3,
            lease_id: "l".into(),
        };
        let (tool, args) = keystroke_call(&lease, &Keystroke::Type("hi".into()), Some("#c"));
        assert_eq!(tool, "browser_type");
        assert_eq!(
            args,
            json!({"browserId":"b","tabId":3,"leaseId":"l","text":"hi","selector":"#c"})
        );
        let (_, newline) = keystroke_call(&lease, &Keystroke::NewLine, None);
        assert_eq!(newline["modifiers"], 8);
        let (tool, send) = keystroke_call(&lease, &Keystroke::Send, None);
        assert_eq!((tool, send.get("modifiers")), ("browser_key", None));
    }

    #[test]
    fn responses_parse_from_json_and_event_streams() {
        let json_body =
            r#"{"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"leaseId":"l"}}}"#;
        assert_eq!(parse_tool_response(json_body).unwrap()["leaseId"], "l");
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"{\\\"typed\\\":true}\"}]}}\n\n";
        assert_eq!(parse_tool_response(sse).unwrap()["typed"], true);
        let lost = r#"{"result":{"structuredContent":{"error":{"code":"LEASE_LOST"}}}}"#;
        assert_eq!(parse_tool_response(lost).unwrap_err().message, "LEASE_LOST");
        let rpc = r#"{"error":{"code":-32602,"message":"bad args"}}"#;
        assert_eq!(
            parse_tool_response(rpc).unwrap_err().code,
            "browser_chat_rpc_error"
        );
        assert!(parse_tool_response("<html>").is_err());
    }

    /// Scripted bezbrowser: answers by tool and records every call. Tab 4 is
    /// the owner's open chat and is never touched; tab 6 is Herder's own tab
    /// when `own_tab` is set; `create` opens tab 9. Each tab replays its
    /// composer texts and then repeats the last one.
    struct Fake {
        calls: RefCell<Vec<(String, Value)>>,
        composer: RefCell<BTreeMap<u64, Vec<&'static str>>>,
        own_tab: bool,
        owner_tab_url: &'static str,
        fail: Option<&'static str>,
    }

    impl Fake {
        fn new(own: Vec<&'static str>) -> Self {
            Self {
                calls: RefCell::default(),
                composer: RefCell::new(BTreeMap::from([
                    (4, vec!["owner draft"]),
                    (6, own.clone()),
                    (9, own),
                ])),
                own_tab: true,
                owner_tab_url: "https://claude.ai/code/project/chan_1?thread=t",
                fail: None,
            }
        }
        fn fresh(own: Vec<&'static str>) -> Self {
            Self {
                own_tab: false,
                ..Self::new(own)
            }
        }
        fn tools(&self) -> Vec<String> {
            self.calls
                .borrow()
                .iter()
                .map(|(tool, _)| tool.clone())
                .collect()
        }
        fn calls_on(&self, tab: u64, tool: &str) -> Vec<Value> {
            self.calls
                .borrow()
                .iter()
                .filter(|(name, args)| name == tool && args["tabId"] == tab)
                .map(|(_, args)| args.clone())
                .collect()
        }
        fn touched(&self, tab: u64) -> bool {
            self.calls
                .borrow()
                .iter()
                .any(|(_, args)| args["tabId"] == tab)
        }
    }

    impl BrowserMcp for Fake {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.calls.borrow_mut().push((tool.into(), args.clone()));
            if self.fail == Some(tool) {
                return Err(ParentSinkError::unknown("browser_chat_tool_error"));
            }
            Ok(match (tool, args["action"].as_str()) {
                ("browser_tabs", Some("list")) => {
                    let mut tabs = vec![json!({"tabId":4,"active":true,
                        "url":self.owner_tab_url})];
                    if self.own_tab {
                        tabs.push(json!({"tabId":6,"url":"https://claude.ai/code/project/chan_1/chat/session_target"}));
                    }
                    json!({"tabs": tabs})
                }
                ("browser_tabs", Some("create")) => {
                    json!({"browserId":"browser","tab":{"tabId":9,"url":"x"},
                           "lease":{"tabId":9,"leaseId":"fresh","fence":1},"sessionId":"s"})
                }
                ("browser_tab_claim", _) => json!({"leaseId":"lease"}),
                ("browser_evaluate", _)
                    if args["expression"].as_str().unwrap().contains("innerText") =>
                {
                    let tab = args["tabId"].as_u64().unwrap();
                    let mut composer = self.composer.borrow_mut();
                    let states = composer.get_mut(&tab).unwrap();
                    let text = if states.len() > 1 {
                        states.remove(0)
                    } else {
                        states[0]
                    };
                    json!({"result":{"value":{"found": text != "<missing>","text":text}}})
                }
                _ => json!({"ok":true}),
            })
        }
    }

    struct ConcurrentFake {
        list_barrier: Barrier,
        next_tab: Mutex<u64>,
    }

    impl ConcurrentFake {
        fn new() -> Self {
            Self {
                list_barrier: Barrier::new(2),
                next_tab: Mutex::new(9),
            }
        }
    }

    impl BrowserMcp for ConcurrentFake {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            match (tool, args["action"].as_str()) {
                ("browser_tabs", Some("list")) => {
                    self.list_barrier.wait();
                    Ok(json!({"tabs": []}))
                }
                ("browser_tabs", Some("create")) => {
                    let mut next_tab = self.next_tab.lock().unwrap();
                    let tab_id = *next_tab;
                    *next_tab += 1;
                    Ok(json!({
                        "tab":{"tabId":tab_id,"url":args["url"]},
                        "lease":{"tabId":tab_id,"leaseId":format!("lease-{tab_id}")}
                    }))
                }
                ("browser_evaluate", _) => Ok(json!({
                    "result":{"value":{"found":true,"text":""}}
                })),
                _ => Ok(json!({"ok":true})),
            }
        }
    }

    fn typed(calls: &[Value]) -> Vec<String> {
        calls
            .iter()
            .map(|args| args["text"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn a_created_tab_carries_its_lease() {
        let created = json!({"tab":{"id":9},"lease":{"leaseId":"l","fence":1}});
        assert_eq!(
            created_lease(&created, "b"),
            Some(Lease {
                browser_id: "b".into(),
                tab_id: 9,
                lease_id: "l".into()
            })
        );
        assert_eq!(created_lease(&json!({"tabId":9,"leaseId":"l"}), "b"), None);
    }

    #[test]
    fn the_plan_lifts_a_draft_out_of_herders_tab() {
        assert_eq!(plan(Composer::Empty), Plan::Send);
        assert_eq!(
            plan(Composer::Busy("mine".into())),
            Plan::PreserveDraft("mine".into())
        );
        assert_eq!(
            plan(Composer::Missing),
            Plan::Fail("browser_chat_composer_missing")
        );
    }

    #[test]
    fn delivery_types_in_herders_own_tab_and_releases_it() {
        let fake = Fake::new(vec!["", "", "hello\n\nworld", ""]);
        let (tab, receipt) = deliver(
            &fake,
            &route(),
            "session_x",
            "hello\nworld",
            Some(6),
            &|_| {},
        );
        let receipt = receipt.unwrap();
        assert_eq!(tab, Some(6));
        assert_eq!(receipt["session_id"], "session_x");
        assert_eq!(receipt["tab_id"], 6);
        assert_eq!(
            fake.tools(),
            vec![
                "browser_tabs",
                "browser_tab_claim",
                "browser_evaluate",
                "browser_evaluate",
                "browser_type",
                "browser_key",
                "browser_type",
                "browser_evaluate",
                "browser_key",
                "browser_evaluate",
                "browser_evaluate",
                "browser_tab_release"
            ]
        );
        let calls = fake.calls.borrow();
        assert!(calls[4].1.get("selector").is_some());
        assert!(calls[6].1.get("selector").is_none());
        assert_eq!(calls[1].1["owner"], tab_owner(&route()));
        drop(calls);
        assert!(
            !fake.touched(4),
            "the owner's tab is never claimed or typed in"
        );
    }

    #[test]
    fn without_its_own_tab_herder_opens_one_in_the_background_and_keeps_it() {
        for (fake, remembered) in [
            (Fake::new(vec![""]), None),
            (Fake::fresh(vec![""]), Some(6)),
        ] {
            let (tab, receipt) = deliver(&fake, &route(), "session_x", "done", remembered, &|_| {});
            assert_eq!(receipt.unwrap()["tab_id"], 9);
            assert_eq!(tab, Some(9));
            let created = fake.calls.borrow()[1].1.clone();
            assert_eq!(
                (created["action"].as_str(), created["active"].as_bool()),
                (Some("create"), Some(false))
            );
            assert_eq!(typed(&fake.calls_on(9, "browser_type")), vec!["done"]);
            assert_eq!(fake.calls_on(9, "browser_tab_release").len(), 1);
            assert!(
                fake.calls_on(9, "browser_tabs").is_empty(),
                "the tab stays open"
            );
            assert!(!fake.touched(4));
            assert!(!fake.touched(6));
        }
    }

    #[test]
    fn a_draft_that_follows_into_herders_tab_is_put_back() {
        // own tab: the draft at planning, then empty after clearing and once sent
        let fake = Fake::new(vec!["line one\nline two", "line one\nline two", "", ""]);
        let (_, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        outcome.unwrap();
        let types = fake.calls_on(6, "browser_type");
        assert_eq!(types[0]["clear"], true);
        assert_eq!(typed(&types), vec!["", "done", "line one", "line two"]);
        let keys = fake.calls_on(6, "browser_key");
        assert_eq!(
            keys.len(),
            2,
            "one send, one Shift+Enter in the restored draft"
        );
        assert_eq!(keys[1]["modifiers"], 8);
        assert!(!fake.touched(4));
    }

    #[test]
    fn a_failed_keystroke_still_releases_the_lease_and_keeps_the_tab() {
        let mut fake = Fake::new(vec![""]);
        fake.fail = Some("browser_type");
        let (tab, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        assert!(outcome.is_err());
        assert_eq!(tab, Some(6));
        assert_eq!(fake.calls_on(6, "browser_tab_release").len(), 1);
    }

    #[test]
    fn composer_timeout_releases_the_lease_and_keeps_the_tab() {
        let fake = Fake::new(vec!["<missing>"]);
        let (tab, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        assert!(outcome.is_err());
        assert_eq!(tab, Some(6));
        assert_eq!(fake.calls_on(6, "browser_tab_release").len(), 1);
    }

    #[test]
    fn release_failure_does_not_change_successful_delivery() {
        let mut fake = Fake::new(vec![""]);
        fake.fail = Some("browser_tab_release");
        let (tab, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        assert_eq!(tab, Some(6));
        assert!(outcome.is_ok());
        assert_eq!(fake.calls_on(6, "browser_key").len(), 1);
    }

    #[test]
    fn failures_before_typing_may_retry_and_typing_failures_stay_unknown() {
        let mut fake = Fake::new(vec![""]);
        fake.fail = Some("browser_tab_claim");
        let (tab, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        assert_eq!(tab, Some(6));
        assert_eq!(outcome.unwrap_err().code, "cloud_sender_unreachable");
        let mut fake = Fake::new(vec![""]);
        fake.fail = Some("browser_type");
        let (_, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        assert_eq!(outcome.unwrap_err().code, "browser_chat_tool_error");
    }

    #[test]
    fn herders_tab_is_awaited_while_it_reloads() {
        let fake = Fake::new(vec!["<missing>", "", ""]);
        let (_, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        outcome.unwrap();
        assert_eq!(typed(&fake.calls_on(6, "browser_type")), vec!["done"]);
    }

    #[test]
    fn a_message_left_in_the_composer_is_unconfirmed() {
        let fake = Fake::new(vec!["", "", "done"]);
        let polls = RefCell::new(0);
        let (_, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {
            *polls.borrow_mut() += 1
        });
        assert_eq!(outcome.unwrap_err().code, "browser_chat_send_unconfirmed");
        assert_eq!(*polls.borrow(), SENT_POLLS);
    }

    #[test]
    fn the_sender_remembers_its_tab_between_deliveries() {
        let dir = std::env::temp_dir().join(format!("herder-tabs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tabs.json");
        let _ = std::fs::remove_file(&file);
        let sender = BrowserChatSender {
            mcp: Fake::fresh(vec![""]),
            routes: BTreeMap::from([("session_a".to_owned(), route())]),
            tab_file: Some(file.clone()),
        };
        sender.send_message("session_a", "m", "k").unwrap();
        assert_eq!(
            read_tab_memory(&file),
            BTreeMap::from([(
                tab_key(&route()),
                TabMemory {
                    tab_id: 9,
                    owner: tab_owner(&route()),
                    browser_id: route().browser_id
                }
            )])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_deliveries_merge_tab_memory_instead_of_losing_a_route() {
        let dir = std::env::temp_dir().join(format!(
            "herder-tabs-race-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tabs.json");
        let first = ChatRoute {
            browser_id: "browser-a".into(),
            url_prefix: "https://claude.ai/code/project/a".into(),
            ..route()
        };
        let second = ChatRoute {
            browser_id: "browser-b".into(),
            url_prefix: "https://claude.ai/code/project/b".into(),
            ..route()
        };
        let sender = Arc::new(BrowserChatSender {
            mcp: ConcurrentFake::new(),
            routes: BTreeMap::from([
                ("session_a".to_owned(), first.clone()),
                ("session_b".to_owned(), second.clone()),
            ]),
            tab_file: Some(file.clone()),
        });

        std::thread::scope(|scope| {
            let first_sender = Arc::clone(&sender);
            let first = scope.spawn(move || first_sender.send_message("session_a", "a", "a"));
            let second_sender = Arc::clone(&sender);
            let second = scope.spawn(move || second_sender.send_message("session_b", "b", "b"));
            first.join().unwrap().unwrap();
            second.join().unwrap().unwrap();
        });

        let memory = read_tab_memory(&file);
        assert_eq!(memory.len(), 2);
        assert!(memory.contains_key(&tab_key(&first)));
        assert!(memory.contains_key(&tab_key(&second)));
        assert_eq!(
            memory
                .values()
                .map(|tab| tab.tab_id)
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from([9, 10])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unrouted_sessions_fail_loudly_instead_of_falling_through() {
        let sender = BrowserChatSender {
            mcp: Fake::new(vec![""]),
            routes: BTreeMap::from([("session_a".to_owned(), route())]),
            tab_file: None,
        };
        assert!(sender.serves("session_a"));
        assert!(!sender.serves("session_b"));
        let error = sender.send_message("session_b", "m", "k").unwrap_err();
        assert_eq!(error.code, "cloud_sender_unreachable");
        assert!(error.message.contains("browser_chat_no_route"));
    }

    #[test]
    fn discovery_failure_is_retryable_before_send() {
        let mut fake = Fake::new(vec![""]);
        fake.fail = Some("browser_tabs");
        let sender = BrowserChatSender {
            mcp: fake,
            routes: BTreeMap::from([(
                "telegram".to_owned(),
                ChatRoute {
                    project: true,
                    ..route()
                },
            )]),
            tab_file: None,
        };
        let error = sender.send_message("session_tg", "m", "k").unwrap_err();
        assert_eq!(error.code, "cloud_sender_unreachable");
        assert!(error.message.contains("before send"));
    }

    #[test]
    fn stdio_script_handshakes_then_calls_once() {
        let script = stdio_script("browser_status", &json!({}));
        let lines: Vec<Value> = script
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["method"], "initialize");
        assert_eq!(lines[1]["method"], "notifications/initialized");
        assert_eq!(lines[2]["params"]["name"], "browser_status");
        assert!(stdio_response(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#).is_none());
        assert!(stdio_response(r#"{"jsonrpc":"2.0","id":2,"result":{}}"#).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn stdio_client_reads_the_call_answer_and_passes_the_client_id() {
        use std::os::unix::fs::PermissionsExt;
        let script = std::env::temp_dir().join(format!("herder-bb-stdio-{}", std::process::id()));
        std::fs::write(
            &script,
            "#!/bin/sh\n[ \"$2\" = herder-test ] || exit 3\nread a; read b; read c\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}' '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"structuredContent\":{\"typed\":true}}}'\nexec sleep 10\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let client = StdioBrowserMcp {
            command: vec![script.to_string_lossy().into_owned()],
            client_id: "herder-test".into(),
        };
        let started = std::time::Instant::now();
        assert_eq!(
            client.call("browser_type", json!({})).unwrap()["typed"],
            true
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        std::fs::remove_file(script).unwrap();
    }

    #[test]
    fn http_client_sends_bearer_from_file_and_parses_the_stream() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = Vec::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                headers.push(lower);
            }
            let mut body = vec![0; length];
            std::io::Read::read_exact(&mut reader, &mut body).unwrap();
            let reply = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"structuredContent\":{\"pressed\":true}}}\n\n";
            write!(
                &stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
            (headers, String::from_utf8(body).unwrap())
        });
        let token = std::env::temp_dir().join(format!("herder-bb-token-{}", std::process::id()));
        std::fs::write(&token, "secret-token-value\n").unwrap();
        let client = HttpBrowserMcp {
            endpoint: format!("http://127.0.0.1:{port}/mcp"),
            token_file: token.clone(),
            client_id: "herder-test".into(),
        };
        let result = client.call("browser_key", json!({"key":"Enter"})).unwrap();
        assert_eq!(result["pressed"], true);
        let (headers, body) = server.join().unwrap();
        assert!(
            headers
                .iter()
                .any(|h| h.trim() == "authorization: bearer secret-token-value")
        );
        assert!(
            headers
                .iter()
                .any(|h| h.trim() == "x-bezbrowser-client-id: herder-test")
        );
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body["params"],
            json!({"name":"browser_key","arguments":{"key":"Enter"}})
        );
        std::fs::remove_file(token).unwrap();
        assert_eq!(
            client.call("x", json!({})).unwrap_err().code,
            "browser_chat_token_unreadable"
        );
    }

    #[test]
    fn http_response_body_loss_is_an_unknown_result_after_dispatch() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = std::io::Read::read(&mut stream, &mut request);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\nconnection: close\r\n\r\n{")
                .unwrap();
        });
        let token =
            std::env::temp_dir().join(format!("herder-bb-token-loss-{}", std::process::id()));
        std::fs::write(&token, "secret-token-value").unwrap();
        let client = HttpBrowserMcp {
            endpoint: format!("http://127.0.0.1:{port}/mcp"),
            token_file: token.clone(),
            client_id: "herder-test".into(),
        };

        assert_eq!(
            client.call("browser_key", json!({})).unwrap_err().code,
            "browser_chat_transport_unknown"
        );
        server.join().unwrap();
        std::fs::remove_file(token).unwrap();
    }
}
