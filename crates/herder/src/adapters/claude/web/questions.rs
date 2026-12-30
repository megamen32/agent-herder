//! Read-only Claude Web inbox. A posted card's tool_result is a receipt, not a vote.
use super::super::channels::{address, session_id, Address};
use super::*;
use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

fn field(i: usize, input: &Value) -> Option<Value> {
    let question = input["question"]
        .as_str()
        .filter(|s| !s.trim().is_empty())?;
    let options:Vec<_>=input["options"].as_array().into_iter().flatten().filter_map(|o|{
        let label=o.as_str().or_else(||o["label"].as_str())?;
        Some(json!({"label":label,"description":o["description"].as_str().or_else(||o["consequence"].as_str())}))
    }).collect();
    Some(
        json!({"id":format!("q{i}"),"question":question,"options":options,"multi":input["multiSelect"]==true,"allow_free_text":false}),
    )
}

fn card(row: &Value, id: &str, fields: Vec<Value>) -> Option<Value> {
    let session = row["id"].as_str()?;
    let url = match row["thread"].as_str().and_then(address) {
        Some(Address::Thread { channel, message }) => {
            format!("https://claude.ai/code/project/{channel}?thread={message}")
        }
        _ => format!(
            "https://claude.ai/code/{}",
            session.replacen("session_", "cse_", 1)
        ),
    };
    let first = fields.first()?;
    Some(
        json!({"id":format!("claude-web:{session}:{id}"),"source":"claude","kind":"user","status":"pending",
        "title":row["title"],"read_only":true,"url":url,"question":first["question"],"fields":fields,
        "session":{"hostId":"claude-web","harness":"claude","nativeSessionId":session}}),
    )
}

// Events arrive newest first. Match by tool/request id, never by question text.
pub(super) fn project(row: &Value, events: &[Value]) -> Vec<Value> {
    let mut closed = BTreeSet::new();
    let mut replies = BTreeSet::new();
    let mut asks = BTreeMap::new();
    let mut decisions = BTreeMap::new();
    let mut posted = BTreeMap::new();
    for event in events {
        let p = &event["payload"];
        match p["type"].as_str() {
            Some("control_response" | "control_cancel_request") => {
                if let Some(id) = p["response"]["request_id"]
                    .as_str()
                    .or_else(|| p["request_id"].as_str())
                {
                    replies.insert(id);
                }
            }
            Some("control_request") => {
                let r = &p["request"];
                if r["subtype"] == "can_use_tool"
                    && r["tool_name"] == "AskUserQuestion"
                    && let (Some(req), Some(id)) =
                        (p["request_id"].as_str(), r["tool_use_id"].as_str())
                {
                    if replies.contains(req) {
                        closed.insert(id);
                    } else {
                        asks.insert(id, &r["input"]);
                    }
                }
            }
            Some("assistant" | "user") => {
                for b in p["message"]["content"].as_array().into_iter().flatten() {
                    if b["type"] == "tool_result"
                        && let Some(id) = b["tool_use_id"].as_str()
                    {
                        closed.insert(id);
                        if let Some(text) = b["content"][0]["text"].as_str()
                            && let Ok(receipt) = serde_json::from_str::<Value>(text)
                            && let Some(mid) = receipt["message_id"].as_str()
                        {
                            posted.insert(mid.to_owned(), id);
                        }
                    }
                    if b["type"] != "tool_use" {
                        continue;
                    }
                    let Some(id) = b["id"].as_str() else { continue };
                    match b["name"].as_str() {
                        Some("AskUserQuestion") => {
                            asks.entry(id).or_insert(&b["input"]);
                        }
                        Some("request_decision" | "mcp__hearthbot__request_decision") => {
                            decisions.insert(id, &b["input"]);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let mut rows: Vec<_> = asks
        .into_iter()
        .filter_map(|(id, input)| {
            if closed.contains(id) {
                return None;
            }
            card(
                row,
                id,
                input["questions"]
                    .as_array()?
                    .iter()
                    .enumerate()
                    .filter_map(|(i, q)| field(i, q))
                    .collect(),
            )
        })
        .collect();
    for d in row["open_decisions"].as_array().into_iter().flatten() {
        if d["answered"] == true || !d["answered_at"].is_null() {
            continue;
        }
        let Some(mid) = d
            .as_str()
            .or_else(|| d["message_id"].as_str())
            .or_else(|| d["id"].as_str())
        else {
            continue;
        };
        let input = posted
            .get(mid)
            .and_then(|id| decisions.get(id))
            .copied()
            .unwrap_or(d);
        if let Some(f) = field(0, input) {
            rows.extend(card(row, mid, vec![f]));
        }
    }
    rows
}

pub(super) type Pause = Arc<Mutex<Option<Instant>>>;

#[derive(Default)]
pub(super) struct Cache {
    seen: BTreeMap<String, (Value, Vec<Value>)>,
    pause: Pause,
}

impl Cache {
    pub(super) async fn scan(&mut self, web: &Web, rows: &[Value]) -> (Vec<Value>, bool) {
        let mut output = vec![];
        let mut partial = false;
        let mut live = BTreeSet::new();
        for row in rows.iter().rev() {
            let Some(id) = row["id"].as_str().filter(|id| web_id(id)) else {
                continue;
            };
            if !live.insert(id) {
                continue;
            }
            let waiting = matches!(
                row["session_status"].as_str(),
                Some("waiting" | "needs_input" | "waiting_for_input" | "blocked")
            ) || row["status_bucket"] == "blocked"
                || row["live_prompt"] == true;
            let stamp = json!([
                row["updated_at"],
                row["session_status"],
                row["status_bucket"],
                row["open_decisions"],
                row["live_prompt"]
            ]);
            let prior = self.seen.get(id);
            let moved = prior.is_some_and(|(old, _)| *old != stamp);
            let decisions = row["open_decisions"]
                .as_array()
                .is_some_and(|a| !a.is_empty());
            if !waiting && !moved && !(prior.is_none() && decisions) {
                if let Some((_, cached)) = prior {
                    output.extend(cached.iter().cloned());
                } else {
                    self.seen.insert(id.into(), (stamp, vec![]));
                }
                continue;
            }
            let path = format!(
                "../code/sessions/{}/events",
                id.replacen("session_", "cse_", 1)
            );
            let page = web
                .fetch(&path, &[("limit", "100"), ("sort_order", "desc")], false)
                .await;
            let Some(events) = page.as_ref().ok().and_then(|v| v["data"].as_array()) else {
                partial = true;
                continue;
            };
            let found = project(row, events);
            output.extend(found.iter().cloned());
            self.seen.insert(id.into(), (stamp, found));
        }
        self.seen.retain(|id, _| live.contains(id.as_str()));
        (output, partial)
    }

    async fn account(&mut self, dir: &Path) -> Result<(Vec<Value>, bool), Fault> {
        let mut web = existing_login(API, dir).await?;
        web.pause = Some(self.pause.clone());
        // The list endpoint rejects the trailing slash used for child paths.
        let mut rows = web.pages("../sessions", None).await?;
        let mut partial = false;
        let channels = web.joined().await.unwrap_or_else(|_| {
            partial = true;
            vec![]
        });
        for c in channels.iter().filter(|c| c["archived_at"].is_null()) {
            let Some(channel) = c["id"]
                .as_str()
                .filter(|s| matches!(address(s), Some(Address::Channel(_))))
            else {
                continue;
            };
            let Ok(threads) = web.threads(channel).await else {
                partial = true;
                continue;
            };
            for t in threads {
                let Some(b) = t["bound_sessions"].as_array().and_then(|a| a.last()) else {
                    continue;
                };
                let Some(id) = session_id(&b["id"]) else {
                    continue;
                };
                rows.push(json!({"id":id,"thread":t["id"],"title":b["title"],"session_status":t["thread_status"],
                    "updated_at":t["last_reply_at"],"status_bucket":b["status_bucket"],"live_prompt":t["thread_waits_on_live_prompt"],"open_decisions":t["open_decisions"]}));
            }
        }
        let (found, failed) = self.scan(&web, &rows).await;
        Ok((found, partial || failed))
    }
}

pub async fn web_questions() -> (Vec<Value>, bool) {
    static STATE: LazyLock<tokio::sync::Mutex<BTreeMap<PathBuf, Cache>>> =
        LazyLock::new(Default::default);
    let mut state = STATE.lock().await;
    let dirs = account_dirs();
    let mut failed = dirs.is_empty();
    let mut rows = vec![];
    state.retain(|dir, _| dirs.contains(dir));
    for dir in dirs {
        state.entry(dir).or_default();
    }
    let reads = state
        .iter_mut()
        .map(|(dir, cache)| tokio::time::timeout(ACCOUNT, cache.account(dir)));
    for result in futures_util::future::join_all(reads).await {
        match result {
            Ok(Ok((found, partial))) => {
                rows.extend(found);
                failed |= partial;
            }
            _ => failed = true,
        }
    }
    (rows, failed)
}
