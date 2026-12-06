//! Parent callbacks typed into a claude.ai chat that is open in the owner's
//! own browser, driven through a bezbrowser MCP server.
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
//!     "session_01Abc": {
//!       "browser_id": "8aff552f-…",
//!       "url_prefix": "https://claude.ai/code/project/chan_01…",
//!       "composer_label": "Write your prompt to Claude"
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
//! A route key is the claude.ai cloud session that asked for the callback;
//! `"*"` serves every cloud session that has no route of its own. Sessions
//! without a route keep the Claude CLI sender.
use super::claude_web_parent::{ClaudeCliCloudSessionSender, CloudSessionSender};
use super::completion::ParentSinkError;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

pub const CONFIG_ENV: &str = "HERDER_BROWSER_CHAT_CONFIG";
const WILDCARD: &str = "*";
const CLAIM_TTL_MS: u64 = 120_000;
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
    pub browser_id: String,
    pub url_prefix: String,
    pub composer_label: String,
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

/// What a delivery does with the composer it found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    Send,
    /// Leave this tab alone and work in a new background tab of the chat.
    FreshTab,
    /// Lift the owner's draft out, send, then type the draft back.
    PreserveDraft(String),
    Fail(&'static str),
}

/// The owner's tab is never edited: a draft or a missing composer there sends
/// the delivery to a fresh tab. Only a draft that follows into the fresh tab
/// (claude.ai keeps drafts per chat) is lifted out and put back.
pub fn plan(found: Composer, fresh_tab: bool) -> Plan {
    match (found, fresh_tab) {
        (Composer::Empty, _) => Plan::Send,
        (Composer::Busy(_) | Composer::Missing, false) => Plan::FreshTab,
        (Composer::Busy(draft), true) => Plan::PreserveDraft(draft),
        (Composer::Missing, true) => Plan::Fail("browser_chat_composer_missing"),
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
            || route.composer_label.is_empty()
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
    routes.get(session).or_else(|| routes.get(WILDCARD))
}

/// CSS selector of the composer the route names. claude.ai shows one composer
/// per open pane, told apart by their aria-label.
pub fn composer_selector(route: &ChatRoute) -> String {
    let label = route
        .composer_label
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!(r#"[data-testid="code-prompt-input"][aria-label="{label}"]"#)
}

/// The tab that shows the route's chat. Several matches resolve to the active
/// one, then to the lowest id, so the choice is deterministic.
pub fn pick_tab(tabs: &Value, route: &ChatRoute) -> Result<u64, ParentSinkError> {
    let mut matches: Vec<(bool, u64)> = tabs["tabs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|tab| {
            tab["url"]
                .as_str()
                .is_some_and(|url| url.starts_with(&route.url_prefix))
        })
        .filter_map(|tab| {
            let id = tab["tabId"].as_u64().or_else(|| tab["id"].as_u64())?;
            Some((tab["active"].as_bool() == Some(true), id))
        })
        .collect();
    matches.sort_by_key(|&(active, id)| (!active, id));
    matches
        .first()
        .map(|&(_, id)| id)
        .ok_or(ParentSinkError::unknown("browser_chat_tab_missing"))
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
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError>;
}

const NEEDS_FRESH_TAB: &str = "browser_chat_needs_fresh_tab";
const FRESH_TAB_POLLS: usize = 40;
const FRESH_TAB_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Types `message` into the routed chat and presses Enter: in the owner's open
/// tab when its composer is empty, otherwise in a background tab that is
/// closed afterwards. Every lease taken is released or closed.
pub fn deliver(
    mcp: &impl BrowserMcp,
    route: &ChatRoute,
    session: &str,
    message: &str,
    pause: &impl Fn(Duration),
) -> Result<Value, ParentSinkError> {
    let selector = composer_selector(route);
    let tabs = mcp.call(
        "browser_tabs",
        json!({"action": "list", "browserId": route.browser_id}),
    )?;
    if let Ok(tab_id) = pick_tab(&tabs, route) {
        let claim = mcp.call(
            "browser_tab_claim",
            json!({"browserId": route.browser_id, "tabId": tab_id,
                   "owner": "herder-callback", "ttlMs": CLAIM_TTL_MS}),
        )?;
        let lease = lease_from_claim(&claim, &route.browser_id, tab_id)?;
        let outcome = attempt(mcp, &lease, &selector, message, false, pause);
        let _ = mcp.call("browser_tab_release", lease_args(&lease));
        match outcome {
            Ok(()) => return Ok(receipt(session, &lease)),
            Err(error) if error.code != NEEDS_FRESH_TAB => return Err(error),
            Err(_) => {}
        }
    }
    let created = mcp.call(
        "browser_tabs",
        json!({"action": "create", "browserId": route.browser_id, "url": route.url_prefix,
               "active": false, "owner": "herder-callback", "ttlMs": CLAIM_TTL_MS}),
    )?;
    let lease = created_lease(&created, &route.browser_id)
        .ok_or(ParentSinkError::unknown("browser_chat_tab_create_failed"))?;
    let outcome = wait_for_composer(mcp, &lease, &selector, pause)
        .and_then(|()| attempt(mcp, &lease, &selector, message, true, pause));
    let mut close = lease_args(&lease);
    close["action"] = json!("close");
    let _ = mcp.call("browser_tabs", close);
    outcome.map(|()| receipt(session, &lease))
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
    fresh_tab: bool,
    pause: &impl Fn(Duration),
) -> Result<(), ParentSinkError> {
    match plan(probe(mcp, lease, selector)?, fresh_tab) {
        Plan::Send => send(mcp, lease, selector, message, pause),
        Plan::FreshTab => Err(ParentSinkError::unknown(NEEDS_FRESH_TAB)),
        Plan::Fail(code) => Err(ParentSinkError::unknown(code)),
        Plan::PreserveDraft(draft) => {
            let mut clear = lease_args(lease);
            clear["selector"] = json!(selector);
            clear["text"] = json!("");
            clear["clear"] = json!(true);
            mcp.call("browser_type", clear)?;
            if probe(mcp, lease, selector)? != Composer::Empty {
                return Err(ParentSinkError::unknown("browser_chat_composer_busy"));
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
                    .map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?;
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
        routes: config.routes,
    }
}

pub struct BrowserChatSender<M> {
    pub mcp: M,
    pub routes: BTreeMap<String, ChatRoute>,
}

impl<M: BrowserMcp> BrowserChatSender<M> {
    pub fn serves(&self, session: &str) -> bool {
        route_for(&self.routes, session).is_some()
    }
}

impl<M: BrowserMcp> CloudSessionSender for BrowserChatSender<M> {
    fn send_message(
        &self,
        session: &str,
        message: &str,
        _input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        let route = route_for(&self.routes, session)
            .ok_or(ParentSinkError::unknown("browser_chat_no_route"))?;
        deliver(&self.mcp, route, session, message, &std::thread::sleep)
    }
}

/// The cloud callback sender every call site uses: the browser chat for routed
/// sessions, the Claude CLI for the rest.
pub struct CloudCallbackSender {
    pub browser: Option<BrowserChatSender<AnyBrowserMcp>>,
    pub cli: ClaudeCliCloudSessionSender,
}

impl Default for CloudCallbackSender {
    fn default() -> Self {
        let browser = std::env::var_os(CONFIG_ENV)
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|raw| match parse_config(&raw) {
                Ok(config) => Some(config),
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

impl CloudSessionSender for CloudCallbackSender {
    fn send_message(
        &self,
        session: &str,
        message: &str,
        input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        match &self.browser {
            Some(browser) if browser.serves(session) => {
                browser.send_message(session, message, input_id)
            }
            _ => self.cli.send_message(session, message, input_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn route() -> ChatRoute {
        ChatRoute {
            browser_id: "browser".into(),
            url_prefix: "https://claude.ai/code/project/chan_1".into(),
            composer_label: "Write your prompt to Claude".into(),
        }
    }

    #[test]
    fn config_requires_complete_https_routes() {
        let ok = r#"{"endpoint":"https://b/mcp","token_file":"/t","routes":{"*":
            {"browser_id":"b","url_prefix":"https://claude.ai/x","composer_label":"L"}}}"#;
        let config = parse_config(ok).unwrap();
        assert_eq!(config.client_id, "herder-callback");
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
    fn a_session_route_wins_over_the_wildcard() {
        let other = ChatRoute {
            composer_label: "other".into(),
            ..route()
        };
        let routes = BTreeMap::from([
            ("*".to_owned(), route()),
            ("session_a".to_owned(), other.clone()),
        ]);
        assert_eq!(route_for(&routes, "session_a"), Some(&other));
        assert_eq!(route_for(&routes, "session_b"), Some(&route()));
        assert_eq!(route_for(&BTreeMap::new(), "session_b"), None);
    }

    #[test]
    fn selector_quotes_the_label() {
        let tricky = ChatRoute {
            composer_label: r#"a"b\c"#.into(),
            ..route()
        };
        assert_eq!(
            composer_selector(&tricky),
            r#"[data-testid="code-prompt-input"][aria-label="a\"b\\c"]"#
        );
    }

    #[test]
    fn tab_choice_prefers_active_then_lowest_id() {
        let tabs = json!({"tabs":[
            {"tabId":9,"url":"https://github.com/"},
            {"tabId":7,"url":"https://claude.ai/code/project/chan_1?thread=x"},
            {"tabId":5,"url":"https://claude.ai/code/project/chan_1"},
            {"tabId":8,"url":"https://claude.ai/code/project/chan_1","active":true}]});
        assert_eq!(pick_tab(&tabs, &route()).unwrap(), 8);
        let inactive = json!({"tabs":[{"tabId":7,"url":"https://claude.ai/code/project/chan_1?t"},
                                      {"id":5,"url":"https://claude.ai/code/project/chan_1"}]});
        assert_eq!(pick_tab(&inactive, &route()).unwrap(), 5);
        assert_eq!(
            pick_tab(&json!({"tabs":[]}), &route()).unwrap_err().code,
            "browser_chat_tab_missing"
        );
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
    /// the owner's open chat; `create` opens tab 9. Each tab replays its
    /// composer texts and then repeats the last one.
    struct Fake {
        calls: RefCell<Vec<(String, Value)>>,
        composer: RefCell<BTreeMap<u64, Vec<&'static str>>>,
        open_tab: bool,
        fail: Option<&'static str>,
    }

    impl Fake {
        fn new(owner_tab: Vec<&'static str>) -> Self {
            Self::with(owner_tab, vec![""])
        }
        fn with(owner_tab: Vec<&'static str>, fresh_tab: Vec<&'static str>) -> Self {
            Self {
                calls: RefCell::default(),
                composer: RefCell::new(BTreeMap::from([(4, owner_tab), (9, fresh_tab)])),
                open_tab: true,
                fail: None,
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
    }

    impl BrowserMcp for Fake {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.calls.borrow_mut().push((tool.into(), args.clone()));
            if self.fail == Some(tool) {
                return Err(ParentSinkError::unknown("browser_chat_tool_error"));
            }
            Ok(match (tool, args["action"].as_str()) {
                ("browser_tabs", Some("list")) if self.open_tab => {
                    json!({"tabs":[{"tabId":4,"url":"https://claude.ai/code/project/chan_1"}]})
                }
                ("browser_tabs", Some("list")) => json!({"tabs":[]}),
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
                    json!({"result":{"value":{"found":true,"text":text}}})
                }
                _ => json!({"ok":true}),
            })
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
    fn the_plan_never_edits_the_owners_tab() {
        let draft = || Composer::Busy("mine".into());
        assert_eq!(plan(Composer::Empty, false), Plan::Send);
        assert_eq!(plan(draft(), false), Plan::FreshTab);
        assert_eq!(plan(Composer::Missing, false), Plan::FreshTab);
        assert_eq!(plan(draft(), true), Plan::PreserveDraft("mine".into()));
        assert_eq!(
            plan(Composer::Missing, true),
            Plan::Fail("browser_chat_composer_missing")
        );
    }

    #[test]
    fn delivery_types_sends_verifies_and_releases() {
        let fake = Fake::new(vec!["", "hello\n\nworld", ""]);
        let receipt = deliver(&fake, &route(), "session_x", "hello\nworld", &|_| {}).unwrap();
        assert_eq!(receipt["ok"], true);
        assert_eq!(receipt["session_id"], "session_x");
        assert_eq!(receipt["tab_id"], 4);
        assert_eq!(
            fake.tools(),
            vec![
                "browser_tabs",
                "browser_tab_claim",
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
        assert!(calls[3].1.get("selector").is_some());
        assert!(calls[5].1.get("selector").is_none());
        assert_eq!(calls[10].1["leaseId"], "lease");
    }

    #[test]
    fn an_owner_draft_sends_through_a_background_tab_that_is_closed() {
        let fake = Fake::new(vec!["my own draft"]);
        let receipt = deliver(&fake, &route(), "session_x", "done", &|_| {}).unwrap();
        assert_eq!(receipt["tab_id"], 9);
        assert!(fake.calls_on(4, "browser_type").is_empty());
        assert!(fake.calls_on(4, "browser_key").is_empty());
        assert_eq!(fake.calls_on(4, "browser_tab_release").len(), 1);
        let created = &fake.calls.borrow()[4].1;
        assert_eq!(
            (created["action"].as_str(), created["active"].as_bool()),
            (Some("create"), Some(false))
        );
        assert_eq!(typed(&fake.calls_on(9, "browser_type")), vec!["done"]);
        let closed = fake.calls_on(9, "browser_tabs");
        assert_eq!(
            (closed[0]["action"].as_str(), closed[0]["leaseId"].as_str()),
            (Some("close"), Some("fresh"))
        );
    }

    #[test]
    fn a_draft_that_follows_into_the_fresh_tab_is_put_back() {
        // fresh tab: the draft on load and at planning, then empty after
        // clearing and once sent
        let fake = Fake::with(
            vec!["line one\nline two"],
            vec!["line one\nline two", "line one\nline two", "", ""],
        );
        deliver(&fake, &route(), "session_x", "done", &|_| {}).unwrap();
        let types = fake.calls_on(9, "browser_type");
        assert_eq!(types[0]["clear"], true);
        assert_eq!(typed(&types), vec!["", "done", "line one", "line two"]);
        let keys = fake.calls_on(9, "browser_key");
        assert_eq!(
            keys.len(),
            2,
            "one send, one Shift+Enter in the restored draft"
        );
        assert_eq!(keys[1]["modifiers"], 8);
        assert!(fake.calls_on(4, "browser_type").is_empty());
    }

    #[test]
    fn a_missing_chat_tab_is_opened_in_the_background() {
        let mut fake = Fake::new(vec![""]);
        fake.open_tab = false;
        let receipt = deliver(&fake, &route(), "session_x", "done", &|_| {}).unwrap();
        assert_eq!(receipt["tab_id"], 9);
        assert!(!fake.tools().contains(&"browser_tab_claim".to_owned()));
    }

    #[test]
    fn a_failed_keystroke_still_releases_the_lease() {
        let mut fake = Fake::new(vec![""]);
        fake.fail = Some("browser_type");
        assert!(deliver(&fake, &route(), "session_x", "done", &|_| {}).is_err());
        assert_eq!(fake.tools().last().unwrap(), "browser_tab_release");
    }

    #[test]
    fn a_message_left_in_the_composer_is_unconfirmed() {
        let fake = Fake::new(vec!["", "done"]);
        let polls = RefCell::new(0);
        let error = deliver(&fake, &route(), "session_x", "done", &|_| {
            *polls.borrow_mut() += 1
        })
        .unwrap_err();
        assert_eq!(error.code, "browser_chat_send_unconfirmed");
        assert_eq!(*polls.borrow(), SENT_POLLS);
    }

    #[test]
    fn unrouted_sessions_fall_through_to_the_cli() {
        let sender = BrowserChatSender {
            mcp: Fake::new(vec![""]),
            routes: BTreeMap::from([("session_a".to_owned(), route())]),
        };
        assert!(sender.serves("session_a"));
        assert!(!sender.serves("session_b"));
        assert_eq!(
            sender.send_message("session_b", "m", "k").unwrap_err().code,
            "browser_chat_no_route"
        );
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
}
