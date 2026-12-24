use super::native::{message, transcript};
use crate::{
    adapters::ahap_dispatch::{Call, Fault},
    application::claude_web_parent::valid_session,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::{Path, PathBuf}, time::Duration};

const API: &str = "https://api.anthropic.com/v1/sessions/";
const ERROR: Fault = Fault { code: -32000, message: "Claude Web unavailable or result unknown", data: None };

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
        "meta":{"claudeWeb":true,"origin":row["origin"],"parentSessionId":row["parent_session_id"]}});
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

struct Web {
    client: Client,
    token: String,
    api: String,
}
impl Web {
    async fn fetch(&self, path: &str, query: &[(&str, &str)], interrupt: bool) -> Result<Value, Fault> {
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

    async fn execute(&self, call: &Call, now: &str) -> Result<Value, Fault> {
        let id = call.params.id.as_deref().unwrap_or_default();
        if call.method() != "listSessions" && !web_id(id) {
            return Err(ERROR);
        }
        let events = format!("{id}/events");
        match call.method() {
            "listSessions" => {
                Ok(Value::Array(self.pages("", None).await?.iter().filter_map(|r| session(r, now)).collect()))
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
            "getSessionMessages" | "getTranscript" | "getRawTranscript" => {
                let mut messages: Vec<_> = self
                    .pages(&events, None)
                    .await?
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, r)| message(r, id, i))
                    .collect();
                if call.method() == "getTranscript" {
                    return Ok(transcript(&messages));
                }
                if call.method() == "getRawTranscript" {
                    return Ok(web_raw(id, &messages));
                }
                let n = call.params.limit.unwrap_or(u32::MAX) as usize;
                Ok(Value::Array(messages.split_off(messages.len().saturating_sub(n))))
            }
            _ => Ok(Value::Null),
        }
    }
}

/// Search and export read a session as raw text: one message per line.
fn web_raw(id: &str, messages: &[Value]) -> Value {
    let lines = messages.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    json!({"bytes_base64":STANDARD.encode(lines),"complete":true,"timestampCoverage":"none",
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

async fn web(api: &str, dir: &Path) -> Result<Web, Fault> {
    let bytes = tokio::fs::read(dir.join(".credentials.json")).await.map_err(|_| ERROR)?;
    let auth: Value = serde_json::from_slice(&bytes).map_err(|_| ERROR)?;
    let token = auth["claudeAiOauth"]["accessToken"].as_str().filter(|s| !s.is_empty()).ok_or(ERROR)?.to_owned();
    let client =
        Client::builder().redirect(Policy::none()).retry(reqwest::retry::never()).build().map_err(|_| ERROR)?;
    Ok(Web { client, token, api: api.into() })
}

async fn bounded<T>(task: impl std::future::Future<Output = Result<T, Fault>>) -> Result<T, Fault> {
    tokio::time::timeout(ACCOUNT, task).await.unwrap_or(Err(ERROR))
}

async fn one(api: &str, dir: &Path, call: &Call) -> Result<Value, Fault> {
    bounded(async { web(api, dir).await?.execute(call, &chrono::Utc::now().to_rfc3339()).await }).await
}

pub(in crate::adapters) async fn request(
    dirs: Vec<PathBuf>,
    rpc: Value,
    call: Call,
    local: Vec<Value>,
) -> (Value, Call, Result<Value, Fault>) {
    let cli = PathBuf::from(std::env::var_os("CLAUDE_BIN").unwrap_or_else(|| "claude".into()));
    futures_util::future::join_all(dirs.iter().map(|dir| super::login::renew(&cli, dir))).await;
    let result = across(API, &dirs, &call).await;
    let result = if call.method() == "listSessions" {
        Ok(merge(local, result, call.params.options.as_ref().and_then(|o| o["cwd"].as_str())))
    } else {
        result
    };
    (rpc, call, result)
}

async fn across(api: &str, dirs: &[PathBuf], call: &Call) -> Result<Value, Fault> {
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
            let body = json!({"has_more":false,"data":[
                {"type":"user","uuid":"u1","message":{"role":"user","content":"найди иголку"}},
                {"type":"assistant","uuid":"u2","message":{"role":"assistant","content":[
                    {"type":"tool_use","name":"mcp__hearthbot__post_message","input":{"text":"Готово"}}]}}]})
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
        assert_eq!(raw["complete"], true);
        assert_eq!(raw["source"], json!({"kind":"native-api","location":"session_ABC","format":"jsonl"}));
        assert!(server.join().unwrap().starts_with("GET /v1/sessions/session_ABC/events"));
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
    let client = Client::builder().no_proxy().build().unwrap();
    let web = Web { client, token: "fixture".into(), api };
    assert_eq!(web.execute(&call, "now").await.unwrap(), json!({"ok":true}));
    server.join().unwrap();
}
