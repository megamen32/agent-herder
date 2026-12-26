use super::native::{message, transcript};
pub(super) mod limit;
use super::times::{said_at, time_coverage, timed};
use crate::{
    adapters::ahap_dispatch::{Call, Fault},
    application::claude_web_parent::valid_session,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::{Path, PathBuf}, time::Duration};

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
        Self { client, token: "fixture".into(), api, rooms: None, patience: PATIENCE }
    }

    pub(super) async fn fetch(&self, path: &str, query: &[(&str, &str)], interrupt: bool) -> Result<Value, Fault> {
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
            .map_err(|_| ERROR)?;
        if !response.status().is_success() {
            return Err(ERROR);
        }
        if interrupt {
            return Ok(json!({"ok":true}));
        }
        let mut buf = vec![];
        while let Some(bytes) = response.chunk().await.map_err(|_| ERROR)? {
            if buf.len() + bytes.len() > 4 * 1024 * 1024 {
                return Err(ERROR);
            }
            buf.extend_from_slice(&bytes);
        }
        serde_json::from_slice(&buf).map_err(|_| ERROR)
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
        for _ in 0..20 {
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
            after = Some(page["last_id"].as_str().ok_or(ERROR)?.to_owned());
        }
        Err(ERROR)
    }

    /// The newest events first, so a long session costs no more than its tail.
    /// The flag tells whether the start of the session was reached.
    async fn recent(&self, id: &str, enough: usize, pages: usize) -> Result<(Vec<Value>, bool), Fault> {
        let path = format!("../code/sessions/{}/events", id.replacen("session_", "cse_", 1));
        let started = tokio::time::Instant::now();
        let (mut found, mut cursor) = (vec![], None::<String>);
        for _ in 0..pages {
            let mut query = vec![("limit", "100"), ("sort_order", "desc")];
            if let Some(cursor) = cursor.as_deref() {
                query.push(("cursor", cursor));
            }
            let mut page = self.fetch(&path, &query, false).await?;
            for mut event in page["data"].as_array_mut().ok_or(ERROR)?.drain(..) {
                let at = event["sequence_num"].as_str().and_then(|n| n.parse().ok()).unwrap_or(0);
                let time = said_at(&event);
                found.extend(message(event["payload"].take(), id, at).map(|said| timed(said, time)));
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
                let (own, mut rows) = tokio::join!(self.pages("", None), self.catalog(account));
                if rows.is_empty() || own.is_ok() {
                    rows.extend(own?.iter().filter_map(|r| session(r, now)));
                }
                Ok(Value::Array(rows))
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

async fn web(api: &str, dir: &Path) -> Result<Web, Fault> {
    let cli = PathBuf::from(std::env::var_os("CLAUDE_BIN").unwrap_or_else(|| "claude".into()));
    super::login::renew(&cli, dir).await;
    let bytes = tokio::fs::read(dir.join(".credentials.json")).await.map_err(|_| ERROR)?;
    let auth: Value = serde_json::from_slice(&bytes).map_err(|_| ERROR)?;
    let token = auth["claudeAiOauth"]["accessToken"].as_str().filter(|s| !s.is_empty()).ok_or(ERROR)?.to_owned();
    let client =
        Client::builder().redirect(Policy::none()).retry(reqwest::retry::never()).build().map_err(|_| ERROR)?;
    Ok(Web { client, token, api: api.into(), rooms: super::channels::memory(), patience: PATIENCE })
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
    let result = across(API, &dirs, &call).await;
    let result = if call.method() == "listSessions" {
        Ok(merge(local, result, call.params.options.as_ref().and_then(|o| o["cwd"].as_str())))
    } else {
        result
    };
    (rpc, call, result)
}

async fn across(api: &str, dirs: &[PathBuf], call: &Call) -> Result<Value, Fault> {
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
mod account_tests {
    use super::*;

    #[test]
    fn a_session_without_a_live_container_is_idle_not_stopped() {
        // "stopped" would register a human STOP that nobody pressed.
        for (connection, status) in [(json!("connected"), "running"), (json!("disconnected"), "idle"), (Value::Null, "idle")] {
            let row = json!({"id":"session_ABC","connection_status":connection});
            assert_eq!(session(&row, "now").unwrap()["status"], status, "{row}");
        }
    }

    #[test]
    fn a_long_chat_is_read_back_only_for_so_long() {
        let seconds = Duration::from_secs;
        for (found, spent, on) in [(3, 1, true), (3, 8, false), (0, 8, true), (200, 1, false)] {
            assert_eq!(read_on(found, 200, seconds(spent), seconds(8)), on, "{found} after {spent}");
        }
    }

    /// Live 25.12 23:43: the messages of a chat with thousands of tool calls were never there in time, so
    /// nothing of it could be read. Its start is not reached here either, but its newest words are given.
    #[tokio::test]
    async fn a_chat_too_long_to_read_in_time_gives_its_newest_messages() {
        use std::io::{BufRead, BufReader, Write};
        let socket = crate::test_ports::loopback_listener();
        let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
        std::thread::spawn(move || {
            for (page, stream) in socket.incoming().enumerate() {
                let mut stream = stream.unwrap();
                BufReader::new(&stream).lines().map(Result::unwrap).take_while(|line| !line.is_empty()).for_each(drop);
                let at = 1000 - page;
                let body = json!({"next_cursor":format!("before-{at}"),"data":[{"sequence_num":at.to_string(),
                    "payload":{"type":"assistant","uuid":format!("u{at}"),"message":{"role":"assistant","content":format!("said {at}")}}}]})
                .to_string();
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let web = Web { patience: Duration::ZERO, ..Web::at(api) };
        let (messages, whole) = web.recent("session_ABC", 200, 50).await.unwrap();
        assert_eq!((messages.len(), whole), (1, false), "{messages:?}");
        assert_eq!(messages[0]["text"], "said 1000");
    }

    #[test]
    fn plural_profiles_win_and_keep_their_order() {
        let dirs = web_dirs(Some("/a/.claude-rc2:/a/.claude-web: :/a/.claude-rc2"), Some("/single"));
        assert_eq!(dirs, vec![PathBuf::from("/a/.claude-rc2"), PathBuf::from("/a/.claude-web")]);
        assert_eq!(web_dirs(None, Some("/single")), vec![PathBuf::from("/single")]);
        assert_eq!(web_dirs(Some(""), Some("/single")), vec![PathBuf::from("/single")]);
        assert!(web_dirs(Some("relative"), None).is_empty());
        assert!(web_dirs(None, None).is_empty());
    }

    #[test]
    fn only_listings_fan_out_and_only_reads_fall_through() {
        assert_eq!(plan("listSessions"), Plan::EveryAccount);
        assert_eq!(plan("getSession"), Plan::FirstThatAnswers);
        assert_eq!(plan("getSessionMessages"), Plan::FirstThatAnswers);
        assert_eq!(plan("listChildren"), Plan::FirstThatAnswers);
        assert_eq!(plan("cancelTurn"), Plan::OwnerThenOnce);
    }

    #[test]
    fn listing_keeps_the_accounts_that_answered() {
        let rows = combine(vec![Err(ERROR), Ok(json!([{"id":"session_A"}])), Ok(json!([{"id":"session_B"}]))]);
        assert_eq!(rows.unwrap(), json!([{"id":"session_A"},{"id":"session_B"}]));
        assert!(combine(vec![Err(ERROR), Err(ERROR)]).is_err());
        assert!(combine(vec![]).is_err());
    }

    #[test]
    fn raw_text_keeps_the_newest_messages_that_fit() {
        let decode = |raw: &Value| String::from_utf8(STANDARD.decode(raw["bytes_base64"].as_str().unwrap()).unwrap()).unwrap();
        let empty = web_raw("session_A", &[]);
        assert_eq!((decode(&empty).as_str(), &empty["complete"]), ("", &json!(false)));
        assert_eq!(decode(&web_raw("session_A", &[json!({"n":1}), json!({"n":2})])), "{\"n\":1}\n{\"n\":2}");
        let long = json!("x".repeat(RAW_LIMIT - 10));
        assert_eq!(decode(&web_raw("session_A", &[json!({"n":1}), long.clone()])), long.to_string());
    }

    fn accounts(root: &Path) -> Vec<PathBuf> {
        ["first", "second"]
            .into_iter()
            .map(|token| {
                let dir = root.join(token);
                std::fs::create_dir(&dir).unwrap();
                let creds = json!({"claudeAiOauth":{"accessToken":token}}).to_string();
                std::fs::write(dir.join(".credentials.json"), creds).unwrap();
                dir
            })
            .collect()
    }

    /// Search and export take a session as raw text; a web session has no file.
    #[tokio::test]
    async fn a_web_session_has_a_raw_transcript() {
        use crate::adapters::ahap_dispatch::{Action, Phase, Profile};
        use std::io::{BufRead, BufReader, Write};
        let root = tempfile::tempdir().unwrap();
        let dirs = accounts(root.path())[..1].to_vec();
        let socket = crate::test_ports::loopback_listener();
        let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = socket.accept().unwrap();
            let line = BufReader::new(&stream).lines().map(Result::unwrap).take_while(|s| !s.is_empty()).next();
            let body = json!({"next_cursor":"","data":[
                {"sequence_num":"2","payload":{"type":"assistant","uuid":"u2","message":{"role":"assistant","content":[
                    {"type":"tool_use","name":"mcp__hearthbot__post_message","input":{"text":"Готово"}}]}}},
                {"sequence_num":"1","payload":{"type":"user","uuid":"u1","message":{"role":"user","content":"найди иголку"}}}]})
            .to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            line.unwrap()
        });
        let profile = Profile::new("claude", &["init", "getRawTranscript"]).unwrap();
        let input = br#"{"jsonrpc":"2.0","id":1,"method":"getRawTranscript","params":{"id":"session_ABC"}}"#;
        let (_, Ok(Action::Invoke(call))) = profile.dispatch(Phase::Ready, input) else { panic!() };
        let raw = across(&api, &dirs, &call).await.unwrap();
        let text = String::from_utf8(STANDARD.decode(raw["bytes_base64"].as_str().unwrap_or_default()).unwrap()).unwrap();
        let rows: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(rows.iter().map(|r| r["text"].as_str().unwrap()).collect::<Vec<_>>(), ["найди иголку", "Готово"]);
        assert_eq!(raw["complete"], false);
        assert_eq!(raw["source"], json!({"kind":"native-api","location":"session_ABC","format":"jsonl"}));
        assert!(server.join().unwrap().starts_with("GET /v1/code/sessions/cse_ABC/events"));
    }

    /// An interrupt goes once, to the account that owns the session; the
    /// other account is only read, never asked to interrupt.
    #[tokio::test]
    async fn an_interrupt_is_sent_once_to_the_owning_account() {
        use crate::adapters::ahap_dispatch::{Action, Phase, Profile};
        use std::io::{BufRead, BufReader, Read, Write};
        let root = tempfile::tempdir().unwrap();
        let dirs = accounts(root.path());
        let socket = crate::test_ports::loopback_listener();
        let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut seen = vec![];
            for _ in 0..3 {
                let (mut stream, _) = socket.accept().unwrap();
                let mut reader = BufReader::new(&stream);
                let lines: Vec<_> =
                    reader.by_ref().lines().map(Result::unwrap).take_while(|s| !s.is_empty()).collect();
                let second = lines.iter().any(|h| h.eq_ignore_ascii_case("authorization: Bearer second"));
                if lines[0].starts_with("POST") {
                    let mut body = [0; 2];
                    reader.read_exact(&mut body).unwrap();
                }
                seen.push((lines[0].clone(), second));
                let (status, body) = match (lines[0].starts_with("POST"), second) {
                    (true, _) => ("204 No Content", String::new()),
                    (false, true) => ("200 OK", json!({"id":"session_ABC"}).to_string()),
                    (false, false) => ("404 Not Found", String::new()),
                };
                write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                    .unwrap();
            }
            seen
        });
        let profile = Profile::new("claude", &["init", "cancelTurn"]).unwrap().with_local_manifest().with_launcher_caps(&["quotaFallback"]);
        let input = br#"{"jsonrpc":"2.0","id":1,"method":"cancelTurn","params":{"id":"session_ABC"}}"#;
        let (_, Ok(Action::Invoke(call))) = profile.dispatch(Phase::Ready, input) else { panic!() };
        assert_eq!(across(&api, &dirs, &call).await.unwrap(), json!({"ok":true}));
        let seen = server.join().unwrap();
        let get = "GET /v1/sessions/session_ABC HTTP/1.1".to_owned();
        let post = "POST /v1/sessions/session_ABC/interrupt HTTP/1.1".to_owned();
        assert_eq!(seen, vec![(get.clone(), false), (get, true), (post, true)]);
    }

    /// The session lives in the second account: the first answers 404.
    #[tokio::test]
    async fn a_session_is_read_from_the_account_that_owns_it() {
        use crate::adapters::ahap_dispatch::{Action, Phase, Profile};
        use std::io::{BufRead, BufReader, Write};
        let root = tempfile::tempdir().unwrap();
        let mut dirs = vec![];
        for (name, token) in [("rc2", "first"), ("web", "second")] {
            let dir = root.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            let creds = json!({"claudeAiOauth":{"accessToken":token}}).to_string();
            std::fs::write(dir.join(".credentials.json"), creds).unwrap();
            dirs.push(dir);
        }
        let socket = crate::test_ports::loopback_listener();
        let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut seen = vec![];
            for _ in 0..2 {
                let (mut stream, _) = socket.accept().unwrap();
                let reader = BufReader::new(&stream);
                let lines: Vec<_> = reader.lines().map(Result::unwrap).take_while(|s| !s.is_empty()).collect();
                let second = lines.iter().any(|h| h.eq_ignore_ascii_case("authorization: Bearer second"));
                seen.push((lines[0].clone(), second));
                let body = if second {
                    json!({"id":"session_ABC","title":"Duet thread","connection_status":"connected",
                        "updated_at":"2026-12-22T21:00:00Z","session_context":{"cwd":"/w"}}).to_string()
                } else {
                    String::new()
                };
                let status = if second { "200 OK" } else { "404 Not Found" };
                write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
            seen
        });
        let profile = Profile::new("claude", &["init", "getSession"]).unwrap();
        let input = br#"{"jsonrpc":"2.0","id":1,"method":"getSession","params":{"id":"session_ABC"}}"#;
        let (_, Ok(Action::Invoke(call))) = profile.dispatch(Phase::Ready, input) else { panic!() };
        let row = across(&api, &dirs, &call).await.unwrap();
        assert_eq!(row["id"], "session_ABC");
        assert_eq!(row["title"], "Duet thread");
        assert_eq!(row["status"], "running");
        let seen = server.join().unwrap();
        assert_eq!(seen[0], ("GET /v1/sessions/session_ABC HTTP/1.1".to_owned(), false));
        assert_eq!(seen[1].1, true);
    }
}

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
