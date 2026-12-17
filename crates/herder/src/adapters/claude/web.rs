use super::native::{message, transcript};
use crate::{
    adapters::ahap_dispatch::{Call, Fault},
    application::claude_web_parent::valid_session,
};
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::Duration};

const API: &str = "https://api.anthropic.com/v1/sessions/";
const ERROR: Fault = Fault { code: -32000, message: "Claude Web unavailable or result unknown", data: None };

pub(super) fn web_id(id: &str) -> bool {
    id.starts_with("session_") && valid_session(id)
}

pub(super) fn session(row: &Value, now: &str) -> Option<Value> {
    let id = row["id"].as_str().filter(|s| web_id(s))?;
    let status = if row["connection_status"] == "connected" { "running" } else { "stopped" };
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
            "getSessionMessages" | "getTranscript" => {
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
                let n = call.params.limit.unwrap_or(u32::MAX) as usize;
                Ok(Value::Array(messages.split_off(messages.len().saturating_sub(n))))
            }
            _ => Ok(Value::Null),
        }
    }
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

pub(in crate::adapters) async fn request(
    dir: &Path,
    rpc: Value,
    call: Call,
    local: Vec<Value>,
) -> (Value, Call, Result<Value, Fault>) {
    let task = async {
        let bytes = tokio::fs::read(dir.join(".credentials.json")).await.map_err(|_| ERROR)?;
        let auth: Value = serde_json::from_slice(&bytes).map_err(|_| ERROR)?;
        let token =
            auth["claudeAiOauth"]["accessToken"].as_str().filter(|s| !s.is_empty()).ok_or(ERROR)?.to_owned();
        let client = Client::builder()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| ERROR)?;
        Web { client, token, api: API.into() }.execute(&call, &chrono::Utc::now().to_rfc3339()).await
    };
    let mut result = tokio::time::timeout(Duration::from_secs(30), task).await.unwrap_or(Err(ERROR));
    if call.method() == "listSessions" {
        result = Ok(merge(local, result, call.params.options.as_ref().and_then(|o| o["cwd"].as_str())));
    }
    (rpc, call, result)
}

#[tokio::test]
async fn web_interrupt_posts_once_to_the_selected_session() {
    use crate::adapters::ahap_dispatch::{Action, Phase, Profile};
    use std::io::{BufRead, BufReader, Read, Write};
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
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
