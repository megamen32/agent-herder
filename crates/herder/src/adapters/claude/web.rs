use super::native::{message, transcript};
mod create;
mod usage;
pub(crate) use usage::spawn_usage;
pub(super) mod questions;
#[cfg(test)]
mod question_tests;
pub(crate) use create::has_routines;
pub(super) mod limit;
use super::times::{ended, said_at, time_coverage, timed};
use crate::{
    adapters::ahap_dispatch::{Call, Fault},
    application::claude_web_parent::valid_session,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}, time::Duration};

const API: &str = "https://api.anthropic.com/v1/sessions/";
pub(super) const ERROR: Fault = Fault { code: -32000, message: "Claude Web unavailable or result unknown", data: None };

pub(super) fn web_id(id: &str) -> bool {
    id.starts_with("session_") && valid_session(id)
}

pub(super) fn session(row: &Value, now: &str) -> Option<Value> {
    let id = row["id"].as_str().filter(|s| web_id(s))?;
    // A session without a live container still accepts messages: nobody stopped it.
    let status = if row["connection_status"] == "connected" { "running" } else { "idle" };
    let mut value = json!({"id":id,"harness":"claude","hostId":"claude-web","status":status,
        "needsPermission":false,"cwd":row["session_context"]["cwd"].as_str().unwrap_or_default(),
        "title":row["title"].as_str().filter(|s| !s.is_empty()).unwrap_or("Untitled session"),
        "lastActivity":row["updated_at"].as_str().or(row["created_at"].as_str()).unwrap_or(now),
        "meta":{"claudeWeb":true,"createdAt":row["created_at"],"origin":row["origin"],"parentSessionId":row["parent_session_id"]}});
    if row["configured_model"].is_string() {
        value["model"] = row["configured_model"].clone();
    }
    Some(value)
}

pub(super) fn children(rows: &[Value], parent: &str, now: &str) -> BTreeMap<String, Value> {
    rows.iter()
        .filter(|r| r["parent_session_id"] == parent && r["id"] != parent)
        .filter_map(|r| Some((r["id"].as_str()?.into(), session(r, now)?)))
        .collect()
}

#[derive(Clone)]
pub(super) struct Web {
    pause: Option<questions::Pause>,
    client: Client,
    token: String,
    pub(super) api: String,
    /// Where the rooms that no list shows are kept.
    pub(super) rooms: Option<PathBuf>,
    /// How long one chat is read back for.
    patience: Duration,
}

/// A long chat holds thousands of events between a few messages. What was found
/// in time is an answer; all of it too late is none.
fn read_on(found: usize, enough: usize, spent: Duration, patience: Duration) -> bool {
    found < enough && (found == 0 || spent < patience)
}

impl Web {
    #[cfg(test)]
    pub(super) fn at(api: String) -> Self {
        let client = Client::builder().no_proxy().build().unwrap();
        Self { pause: Default::default(), client, token: "fixture".into(), api, rooms: None, patience: PATIENCE }
    }

    pub(super) async fn fetch(&self, path: &str, query: &[(&str, &str)], interrupt: bool) -> Result<Value, Fault> {
        self.fetch_checked(path, query, interrupt).await.map_err(|_| ERROR)
    }

    pub(super) async fn fetch_checked(&self, path: &str, query: &[(&str, &str)], interrupt: bool) -> Result<Value, super::link::Failure> {
        use super::link::Failure;
        if let Some(left) = self.pause.as_ref().and_then(|p| *p.lock().unwrap()).and_then(|t| t.checked_duration_since(std::time::Instant::now())) {
            return Err(Failure::Wait(left.as_secs()+1));
        }
        let url = format!("{}{path}", self.api);
        let req = if interrupt {
            self.client.post(url).json(&json!({}))
        } else {
            self.client.get(url).query(query)
        };
        let mut response = req
            .bearer_auth(&self.token)
            .header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", "ccr-byoc-2025-07-29")
            .send()
            .await
            .map_err(|_| Failure::Unavailable)?;
        if !response.status().is_success() {
            return Err(match response.status().as_u16() {
                401 => Failure::Expired,
                402 | 403 => Failure::Refused,
                404 => Failure::Missing,
                429 => {
                    let seconds = response.headers().get("retry-after")
                        .and_then(|v| v.to_str().ok()?.parse().ok()).unwrap_or(30);
                    if let Some(pause) = &self.pause {
                        *pause.lock().unwrap() = std::time::Instant::now().checked_add(Duration::from_secs(seconds.max(1)));
                    }
                    Failure::Wait(seconds)
                },
                _ => Failure::Unavailable,
            });
        }
        if interrupt {
            return Ok(json!({"ok":true}));
        }
        let mut buf = vec![];
        while let Some(bytes) = response.chunk().await.map_err(|_| Failure::Invalid)? {
            if buf.len() + bytes.len() > 4 * 1024 * 1024 {
                return Err(Failure::Invalid);
            }
            buf.extend_from_slice(&bytes);
        }
        serde_json::from_slice(&buf).map_err(|_| Failure::Invalid)
    }

    async fn get(&self, id: &str) -> Result<Value, Fault> {
        if !web_id(id) {
            return Err(ERROR);
        }
        let row = self.fetch(id, &[], false).await?;
        if row["id"] != id {
            return Err(ERROR);
        }
        Ok(row)
    }

    async fn pages(&self, path: &str, parent: Option<&str>) -> Result<Vec<Value>, Fault> {
        let mut rows = vec![];
        let mut after = None;
        let mut seen = BTreeSet::new();
        // Only the account catalog is unbounded; histories and scoped calls keep their existing budgets.
        let pages = if path.is_empty() && parent.is_none() { usize::MAX } else { 20 };
        for _ in 0..pages {
            let mut query = vec![("limit", "100")];
            if let Some(p) = parent {
                query.push(("parent_session_id", p));
            }
            if let Some(a) = after.as_deref() {
                query.push(("after_id", a));
            }
            let mut page = self.fetch(path, &query, false).await?;
            rows.append(page.get_mut("data").and_then(Value::as_array_mut).ok_or(ERROR)?);
            if page["has_more"] != true {
                return Ok(rows);
            }
            after = super::channels::next_cursor(&mut seen, &page["last_id"])?;
            if after.is_none() { return Err(ERROR); }
        }
        Err(ERROR)
    }

    /// The newest events first, so a long session costs no more than its tail.
    /// The flag tells whether the start of the session was reached.
    async fn recent(&self, id: &str, enough: usize, pages: usize) -> Result<(Vec<Value>, bool), Fault> {
        let path = format!("../code/sessions/{}/events", id.replacen("session_", "cse_", 1));
        let started = tokio::time::Instant::now();
        let (mut found, mut cursor, mut turn_end) = (vec![], None::<String>, None);
        for _ in 0..pages {
            let mut query = vec![("limit", "100"), ("sort_order", "desc")];
            if let Some(cursor) = cursor.as_deref() {
                query.push(("cursor", cursor));
            }
            let mut page = self.fetch(&path, &query, false).await?;
            for mut event in page["data"].as_array_mut().ok_or(ERROR)?.drain(..) {
                let at = event["sequence_num"].as_str().and_then(|n| n.parse().ok()).unwrap_or(0);
                let time = said_at(&event);
                if event["payload"]["type"] == "result" {
                    turn_end = Some(event["payload"]["is_error"] == true);
                }
                found.extend(message(event["payload"].take(), id, at).map(|said| ended(&mut turn_end, timed(said, time))));
            }
            cursor = match &page["next_cursor"] {
                Value::String(next) if !next.is_empty() => Some(next.clone()),
                Value::Number(next) => Some(next.to_string()),
                _ => None,
            };
            if cursor.is_none() || !read_on(found.len(), enough, started.elapsed(), self.patience) {
                break;
            }
        }
        found.truncate(enough);
        found.reverse();
        Ok((found, cursor.is_none()))
    }

    pub(super) async fn execute(&self, call: &Call, account: &Path, now: &str) -> Result<Value, Fault> {
        let id = call.params.id.as_deref().unwrap_or_default();
        if call.method() == "getSession" && call.params.options.as_ref().is_some_and(|o| o["includeLimit"] == true) {
            return self.with_limit(call, id, now).await;
        }
        if let Some(at) = super::channels::address(id) {
            return self.channel_call(at, call).await;
        }
        if call.method() != "listSessions" && !web_id(id) {
            return Err(ERROR);
        }
        let events = format!("{id}/events");
        match call.method() {
            "listSessions" => {
                let own = self.pages("", None).await;
                let native = own.as_deref().unwrap_or_default();
                let rows = self.catalog(account, native).await;
                if rows.is_empty() && own.is_err() {
                    return Err(ERROR);
                }
                Ok(Value::Array(super::channels::catalog_rows(rows, native, now)))
            }
            "getSession" => session(&self.get(id).await?, now).ok_or(ERROR),
            "getParent" => {
                let row = self.get(id).await?;
                let Some(parent) = row["parent_session_id"].as_str() else { return Ok(Value::Null) };
                session(&self.get(parent).await?, now).ok_or(ERROR)
            }
            "listChildren" => {
                let mut found = children(&self.pages("", Some(id)).await?, id, now);
                let events = self.pages(&events, None).await?;
                for child in references(&events, id, &found) {
                    if let Ok(row) = self.get(&child).await {
                        found.extend(children(&[row], id, now));
                    }
                }
                Ok(Value::Array(found.into_values().collect()))
            }
            "cancelTurn" => self.fetch(&format!("{id}/interrupt"), &[], true).await,
            "getSessionMessages" => {
                let enough = call.params.limit.unwrap_or(u32::MAX) as usize;
                Ok(Value::Array(self.recent(id, enough, 50).await?.0))
            }
            "getTranscript" => Ok(transcript(&self.recent(id, usize::MAX, 20).await?.0)),
            "getRawTranscript" => Ok(web_raw(id, &self.recent(id, usize::MAX, 20).await?.0)),
            _ => Ok(Value::Null),
        }
    }
}

/// Room for the text in one frame to the owner, base64 included.
const RAW_LIMIT: usize = 2 * 1024 * 1024;

/// Search and export read a session as raw text: one message per line, the
/// newest that fit. Tool calls and reasoning stay on claude.ai, so it never
/// claims to be complete.
pub(super) fn web_raw(id: &str, messages: &[Value]) -> Value {
    let mut size = 0;
    let mut lines: Vec<_> = messages
        .iter()
        .rev()
        .map(Value::to_string)
        .take_while(|line| {
            size += line.len() + 1;
            size <= RAW_LIMIT
        })
        .collect();
    lines.reverse();
    json!({"bytes_base64":STANDARD.encode(lines.join("\n")),"complete":false,"timestampCoverage":time_coverage(messages),
        "limitations":["Messages only: tool calls, tool results and reasoning are not included."],
        "source":{"kind":"native-api","location":id,"format":"jsonl"}})
}

pub(super) fn references(events: &[Value], parent: &str, found: &BTreeMap<String, Value>) -> Vec<String> {
    let re = regex::Regex::new(r"\bsession_[A-Za-z0-9]+\b").unwrap();
    let mut ids = Vec::new();
    for event in events {
        for m in re.find_iter(&event.to_string()) {
            let s = m.as_str();
            if s != parent && !found.contains_key(s) && !ids.iter().any(|id| id == s) {
                ids.push(s.to_owned());
            }
            if ids.len() == 100 {
                return ids;
            }
        }
    }
    ids
}

pub(super) fn merge(mut local: Vec<Value>, remote: Result<Value, Fault>, cwd: Option<&str>) -> Value {
    if let Ok(Value::Array(rows)) = remote {
        local.extend(rows);
    }
    local.retain(|r| cwd.is_none_or(|p| r["cwd"] == p));
    local.sort_by(|a, b| b["lastActivity"].as_str().cmp(&a["lastActivity"].as_str()));
    let mut seen = std::collections::HashSet::new();
    local.retain(|r| seen.insert((r["hostId"].clone(), r["id"].clone())));
    Value::Array(local)
}

/// Claude Web profiles, in the order they are tried: the plural setting
/// (colon-separated, like the callback transport) wins over the single one.
pub(crate) fn web_dirs(plural: Option<&str>, single: Option<&str>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let listed = plural.filter(|s| !s.trim().is_empty()).map(|s| s.split(':').collect::<Vec<_>>());
    for dir in listed.unwrap_or_else(|| single.into_iter().collect()) {
        let dir = PathBuf::from(dir.trim());
        if dir.is_absolute() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// One listing over every account: rows of the accounts that answered.
/// It fails only when no account answered, so one expired login does not
/// hide the sessions of the others.
pub(super) fn combine(results: Vec<Result<Value, Fault>>) -> Result<Value, Fault> {
    let mut rows = Vec::new();
    let mut answered = false;
    for result in results {
        if let Ok(Value::Array(found)) = result {
            answered = true;
            rows.extend(found);
        }
    }
    if answered { Ok(Value::Array(rows)) } else { Err(ERROR) }
}

/// How a call is spread over the configured accounts.
#[derive(Debug, PartialEq)]
pub(super) enum Plan {
    /// Ask every account at once; keep the ones that answered in time.
    EveryAccount,
    /// Reads: the first account that answers owns the session.
    FirstThatAnswers,
    /// Mutations: find the owner with a read, then send exactly once and
    /// report that one outcome, never retrying on another account.
    OwnerThenOnce,
}

pub(super) fn plan(method: &str) -> Plan {
    match method {
        "listSessions" => Plan::EveryAccount,
        "cancelTurn" => Plan::OwnerThenOnce,
        _ => Plan::FirstThatAnswers,
    }
}

/// Each account gets its own deadline, so a stalled one cannot hide the rest.
const ACCOUNT: Duration = Duration::from_secs(15);
/// Leaves room within that for the login and the last page.
const PATIENCE: Duration = Duration::from_secs(8);

pub(super) async fn web(api: &str, dir: &Path) -> Result<Web, Fault> {
    let cli = PathBuf::from(std::env::var_os("CLAUDE_BIN").unwrap_or_else(|| "claude".into()));
    super::login::renew(&cli, dir).await;
    existing_login(api, dir).await
}

async fn existing_login(api: &str, dir: &Path) -> Result<Web, Fault> {
    let bytes = tokio::fs::read(dir.join(".credentials.json")).await.map_err(|_| ERROR)?;
    let auth: Value = serde_json::from_slice(&bytes).map_err(|_| ERROR)?;
    let token = auth["claudeAiOauth"]["accessToken"].as_str().filter(|s| !s.is_empty()).ok_or(ERROR)?.to_owned();
    let client =
        Client::builder().redirect(Policy::none()).retry(reqwest::retry::never()).build().map_err(|_| ERROR)?;
    Ok(Web { pause: Default::default(), client, token, api: api.into(), rooms: super::channels::memory(), patience: PATIENCE })
}

async fn bounded<T>(task: impl std::future::Future<Output = Result<T, Fault>>) -> Result<T, Fault> {
    tokio::time::timeout(ACCOUNT, task).await.unwrap_or(Err(ERROR))
}

async fn one(api: &str, dir: &Path, call: &Call) -> Result<Value, Fault> {
    bounded(async { web(api, dir).await?.execute(call, dir, &chrono::Utc::now().to_rfc3339()).await }).await
}

pub(in crate::adapters) async fn request(
    dirs: Vec<PathBuf>,
    rpc: Value,
    call: Call,
    local: Vec<Value>,
) -> (Value, Call, Result<Value, Fault>) {
    if call.method() == "getSession" && call.params.options.as_ref().is_some_and(|o| o["exportLink"] == true) {
        let id = call.params.id.clone().unwrap_or_default();
        let receipt = super::link::run(API, dirs, &id).await;
        return (rpc, call, Ok(json!({"id":id,"export":receipt})));
    }
    let result = across(API, &dirs, &call).await;
    let result = if call.method() == "listSessions" {
        Ok(merge(local, result, call.params.options.as_ref().and_then(|o| o["cwd"].as_str())))
    } else {
        result
    };
    (rpc, call, result)
}

async fn across(api: &str, dirs: &[PathBuf], call: &Call) -> Result<Value, Fault> {
    if call.method() == "createSession" {
        return create::request(api, dirs, call.params.options.as_ref().ok_or(ERROR)?).await;
    }
    if call.method() == "listHistory" {
        let webs = futures_util::future::join_all(dirs.iter().map(|dir| bounded(web(api, dir)))).await;
        let webs: Vec<_> = webs.into_iter().flatten().collect();
        return super::span::history(&webs, call, super::span::WAIT).await;
    }
    match plan(call.method()) {
        Plan::EveryAccount => {
            combine(futures_util::future::join_all(dirs.iter().map(|dir| one(api, dir, call))).await)
        }
        Plan::FirstThatAnswers => {
            for dir in dirs {
                if let Ok(value) = one(api, dir, call).await {
                    return Ok(value);
                }
            }
            Err(ERROR)
        }
        Plan::OwnerThenOnce => {
            let id = call.params.id.as_deref().unwrap_or_default();
            for dir in dirs {
                if bounded(async { web(api, dir).await?.get(id).await }).await.is_ok() {
                    return one(api, dir, call).await;
                }
            }
            Err(ERROR)
        }
    }
}

#[cfg(test)]
mod account_tests;

#[tokio::test]
async fn web_interrupt_posts_once_to_the_selected_session() {
    use crate::adapters::ahap_dispatch::{Action, Phase, Profile};
    use std::io::{BufRead, BufReader, Read, Write};
    let socket = crate::test_ports::loopback_listener();
    let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = socket.accept().unwrap();
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, "POST /v1/sessions/session_ABC/interrupt HTTP/1.1\r\n");
        let headers: Vec<_> =
            reader.by_ref().lines().map(Result::unwrap).take_while(|s| !s.is_empty()).collect();
        assert!(headers.iter().any(|h| h.eq_ignore_ascii_case("authorization: Bearer fixture")));
        let mut body = [0; 2];
        reader.read_exact(&mut body).unwrap();
        assert_eq!(&body, b"{}");
        stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap();
    });
    let profile = Profile::new("claude", &["init", "cancelTurn"]).unwrap().with_local_manifest().with_launcher_caps(&["quotaFallback"]);
    let input = br#"{"jsonrpc":"2.0","id":1,"method":"cancelTurn","params":{"id":"session_ABC"}}"#;
    let (_, Ok(Action::Invoke(call))) = profile.dispatch(Phase::Ready, input) else { panic!() };
    let web = Web::at(api);
    assert_eq!(web.execute(&call, Path::new("/account"), "now").await.unwrap(), json!({"ok":true}));
    server.join().unwrap();
}

fn account_dirs() -> Vec<PathBuf> {
    let mut dirs = web_dirs(
        std::env::var("HERDER_CLAUDE_WEB_CONFIG_DIRS").ok().as_deref(),
        std::env::var("HERDER_CLAUDE_WEB_CONFIG_DIR").ok().as_deref(),
    );
    if dirs.is_empty() && let Some(home) = std::env::home_dir() {
        dirs = [".claude-web", ".claude-rc2", ".claude-rc", ".claude-web2"].map(|d|home.join(d))
            .into_iter().filter(|p|p.join(".credentials.json").is_file()).collect();
    }
    dirs
}

// The owner list is synchronous and can itself run inside a Tokio runtime.
// Keep this bounded read on its own thread, sharing the page budget across jobs.
pub(crate) fn cost_pages() -> impl FnMut(&str, Option<&str>) -> Option<Value> {
    let dirs = account_dirs();
    let mut budget = 4;
    move |id, after| {
        if !web_id(id) || budget == 0 || dirs.is_empty() { return None; }
        let path = format!("../code/sessions/{}/events", id.replacen("session_", "cse_", 1));
        std::thread::scope(|scope| scope.spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
            runtime.block_on(async {
                for dir in &dirs {
                    if budget == 0 { break; }
                    budget -= 1;
                    let read = async {
                        let mut query = vec![("limit", "100"), ("sort_order", "desc")];
                        if let Some(cursor) = after { query.push(("cursor", cursor)); }
                        let page = existing_login(API, dir).await?.fetch(&path, &query, false).await?;
                        page["data"].as_array().ok_or(ERROR)?;
                        Ok::<_,Fault>(page)
                    };
                    if let Ok(Ok(page)) = tokio::time::timeout(Duration::from_secs(2), read).await { return Some(page); }
                }
                None
            })
        }).join().ok().flatten())
    }
}
