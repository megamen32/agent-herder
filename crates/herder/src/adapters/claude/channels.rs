//! Channels of a claude.ai account: projects, Duet rooms and their threads.
//!
//! A channel (`chan_…`) outlives the sessions that answer in it, so it is a
//! session of its own here; `meta.sessionId` names the one that answers now.
//! A thread is its bound session, or the message (`cmsg_…`) it hangs on when
//! the channel itself answers in it. The channel is the parent of its threads.
use super::web::{Web, session, web_id, web_raw};
use super::native::transcript;
use crate::adapters::ahap_dispatch::{Call, Fault};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::time::Instant;

/// Relative to the sessions endpoint, like every path of `Web`.
const CHANNELS: &str = "../code/channels";
const PAGES: usize = 20;
/// How old the catalog may get before a listing starts to renew it.
const FRESH: Duration = Duration::from_secs(90);
/// Only the very first listing waits for the catalog, and not for long.
const FIRST: Duration = Duration::from_secs(8);
const ERROR: Fault = super::web::ERROR;

#[derive(Debug, PartialEq)]
pub(super) enum Address {
    Channel(String),
    Thread { channel: String, message: String },
}

/// A message id starts with the id of its channel: `cmsg_` + 24 + its own part.
pub(super) fn address(id: &str) -> Option<Address> {
    let plain = |s: &str| !s.is_empty() && s.len() < 128 && s.bytes().all(|b| b.is_ascii_alphanumeric());
    if let Some(rest) = id.strip_prefix("chan_").filter(|rest| plain(rest)) {
        return Some(Address::Channel(format!("chan_{rest}")));
    }
    let rest = id.strip_prefix("cmsg_").filter(|rest| plain(rest) && rest.len() > 24)?;
    Some(Address::Thread { channel: format!("chan_{}", &rest[..24]), message: id.into() })
}

/// `cse_X` and `session_X` are one session.
pub(super) fn session_id(value: &Value) -> Option<String> {
    let id = value.as_str()?;
    let id = id.strip_prefix("cse_").map_or(id.to_owned(), |rest| format!("session_{rest}"));
    web_id(&id).then_some(id)
}

/// Rooms and the main chat of Duet, unlike projects, are in no list.
fn duet(channel: &Value) -> bool {
    channel["template"].as_str().is_some_and(|name| name.starts_with("aibo"))
}

fn head(text: &str) -> &str {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("Untitled thread");
    line.char_indices().nth(120).map_or(line, |(end, _)| &line[..end])
}

fn row(id: &str, title: &str, at: &Value, running: bool, meta: Value) -> Value {
    let mut row = json!({"id":id,"harness":"claude","hostId":"claude-web","needsPermission":false,"cwd":"",
        "status":if running { "running" } else { "idle" },"title":title,"meta":meta});
    if at.is_string() {
        row["lastActivity"] = at.clone();
    }
    row
}

pub(super) fn channel_row(channel: &Value, running: bool) -> Option<Value> {
    let id = channel["id"].as_str().filter(|id| matches!(address(id), Some(Address::Channel(_))))?;
    let title = channel["name"].as_str().filter(|name| !name.trim().is_empty()).unwrap_or("Untitled channel");
    Some(row(id, title, &channel["last_activity_at"], running, json!({"claudeWeb":true,
        "kind":if duet(channel) { "duet" } else { "project" },"createdAt":channel["created_at"],
        "sessionId":session_id(&channel["channel_session_id"])})))
}

/// A thread without a session of its own is answered by its channel's one.
pub(super) fn thread_row(channel: &Value, thread: &Value) -> Option<Value> {
    let own = thread["bound_sessions"].as_array().into_iter().flatten().rev().find_map(|s| session_id(&s["id"]));
    let id = own.as_deref().or(thread["id"].as_str().filter(|id| address(id).is_some()))?;
    let status = thread["thread_status"].as_str().unwrap_or_default();
    let at = if thread["last_reply_at"].is_string() { &thread["last_reply_at"] } else { &thread["created_at"] };
    let mut row = row(id, head(thread["body"].as_str().unwrap_or_default()), at, status == "working",
        json!({"claudeWeb":true,"kind":"thread","startSign":"project_thread","createdAt":thread["created_at"],"threadId":thread["id"],"threadStatus":status,
            "sessionId":own.clone().or(session_id(&channel["channel_session_id"]))}));
    row["parentThreadId"] = channel["id"].clone();
    Some(row)
}

/// The text of a message. Some are stored as an envelope; a progress checklist
/// is not something anybody said.
fn said(body: &str) -> Option<String> {
    let text = match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(envelope)) if envelope.get("kind").is_some_and(|kind| kind == "status") => return None,
        Ok(Value::Object(envelope)) => {
            ["content", "text"].iter().find_map(|key| envelope.get(*key)?.as_str()).unwrap_or(body).to_owned()
        }
        _ => body.to_owned(),
    };
    (!text.trim().is_empty()).then_some(text)
}

/// What people see in the channel, oldest first.
pub(super) fn messages(mut rows: Vec<Value>, limit: usize) -> Vec<Value> {
    rows.sort_by(|a, b| a["created_at"].as_str().cmp(&b["created_at"].as_str()));
    let mut found: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let text = said(row["body"].as_str()?)?;
            let role = if row["author_account_id"].is_string() { "user" } else { "assistant" };
            Some(json!({"id":row["id"],"role":role,"text":text,"timestamp":row["created_at"]}))
        })
        .collect();
    found.split_off(found.len().saturating_sub(limit))
}

/// Where the messages of an address are, and whether the newest come first: a channel is served from
/// its newest message, a thread from its first.
pub(super) fn place(at: &Address) -> (String, bool) {
    match at {
        Address::Channel(id) => (format!("{CHANNELS}/{id}/timeline"), true),
        Address::Thread { channel, message } => (format!("{CHANNELS}/{channel}/threads/{message}"), false),
    }
}

/// Channels named in `text` that are not known yet.
fn mentioned(text: &str, known: &BTreeSet<String>) -> BTreeSet<String> {
    static CHANNEL: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\bchan_01[A-Za-z0-9]{22}\b").unwrap());
    CHANNEL.find_iter(text).map(|m| m.as_str().to_owned()).filter(|id| !known.contains(id)).collect()
}

/// Account-owned session rows may already carry room links, even when no
/// joined channel mentions them. Every candidate must still open as this account.
fn session_room_seeds(rows: &[Value]) -> BTreeSet<String> {
    let known = BTreeSet::new();
    rows.iter()
        .flat_map(|row| mentioned(&row.to_string(), &known))
        .collect()
}

/// A session may appear in both native lists. The channel row owns its
/// hierarchy; the standalone row still supplies session-specific fields.
pub(super) fn catalog_rows(channels: Vec<Value>, own: &[Value], now: &str) -> Vec<Value> {
    let mut native: HashMap<_, _> = own
        .iter()
        .filter_map(|row| {
            let session = session(row, now)?;
            Some((session["id"].as_str()?.to_owned(), session))
        })
        .collect();
    let mut merged = Vec::new();
    let mut seen = BTreeSet::new();
    for mut row in channels {
        let Some(id) = row["id"].as_str() else { continue };
        if !seen.insert(id.to_owned()) {
            continue;
        }
        if let Some(extra) = native.remove(id) {
            row["cwd"] = extra["cwd"].clone();
            if let Some(model) = extra.get("model") {
                row["model"] = model.clone();
            }
            if row["lastActivity"].is_null() {
                row["lastActivity"] = extra["lastActivity"].clone();
            }
        }
        merged.push(row);
    }
    // Keep the native listing's order rather than returning hash-map order.
    merged.extend(own.iter().filter_map(|row| native.remove(row["id"].as_str()?)));
    merged
}

/// End on a missing cursor; a cursor the server already returned is not another page.
pub(super) fn next_cursor(seen: &mut BTreeSet<String>, cursor: &Value) -> Result<Option<String>, Fault> {
    let next = cursor.as_str().filter(|next| !next.is_empty()).map(str::to_owned);
    if next.as_ref().is_some_and(|next| !seen.insert(next.clone())) { return Err(ERROR); }
    Ok(next)
}

fn due(looking: bool, attempted: Option<Instant>, now: Instant) -> bool {
    !looking && attempted.is_none_or(|at| now.duration_since(at) >= FRESH)
}

#[derive(Default)]
struct Catalog {
    rows: Vec<Value>,
    attempted: Option<Instant>,
    looking: bool,
}

struct Look(Arc<Mutex<Catalog>>);
impl Drop for Look {
    fn drop(&mut self) {
        locked(&self.0).looking = false;
    }
}

static CATALOGS: LazyLock<Mutex<HashMap<(String, PathBuf), Arc<Mutex<Catalog>>>>> = LazyLock::new(Mutex::default);

fn locked<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Rooms found once. Their mention scrolls away, so they are kept on disk next
/// to nothing secret: only ids.
pub(super) fn memory() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join("claude-channels.json"))
}
fn recall(file: Option<&Path>) -> BTreeSet<String> {
    file.and_then(|file| std::fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}
fn remember(file: Option<&Path>, ids: &BTreeSet<String>) {
    static WRITER: Mutex<()> = Mutex::new(());
    let _one = locked(&WRITER);
    let Some(file) = file else { return };
    let mut all = recall(Some(file));
    let before = all.len();
    all.extend(ids.iter().cloned());
    if all.len() > before
        && let Ok(bytes) = serde_json::to_vec(&all)
    {
        let next = file.with_extension("json.new");
        let _ = std::fs::write(&next, bytes).and_then(|()| std::fs::rename(&next, file));
    }
}

impl Web {
    async fn channel(&self, id: &str) -> Result<Value, Fault> {
        let mut reply = self.fetch(&format!("{CHANNELS}/{id}"), &[], false).await?;
        let channel = reply["channel"].take();
        if channel["id"] == id { Ok(channel) } else { Err(ERROR) }
    }

    /// Pages of messages in the order they are served, until `enough` rows are there.
    /// A failed extension of the catalog scan must not hide the pages the old budget already covered.
    async fn talk(&self, path: &str, enough: usize, pages: Option<usize>) -> Result<Vec<Value>, Fault> {
        let (mut rows, mut cursor, mut seen) = (vec![], None::<String>, BTreeSet::new());
        for index in 0..pages.unwrap_or(usize::MAX) {
            let mut query = vec![("limit", "100")];
            if let Some(cursor) = cursor.as_deref() {
                query.push(("cursor", cursor));
            }
            let mut page = match self.fetch(path, &query, false).await {
                Err(_) if pages.is_none() && index >= PAGES => {
                    eprintln!("Claude Web: extended Duet timeline unavailable; the catalog kept the pages already read");
                    break;
                }
                reply => reply?,
            };
            rows.append(page["data"].as_array_mut().ok_or(ERROR)?);
            if rows.len() >= enough { break; }
            cursor = next_cursor(&mut seen, &page["next_cursor"])?;
            if cursor.is_none() { break; }
        }
        Ok(rows)
    }

    pub(super) async fn joined(&self) -> Result<Vec<Value>, Fault> {
        self.joined_pages(Some(PAGES)).await
    }

    async fn joined_pages(&self, pages: Option<usize>) -> Result<Vec<Value>, Fault> {
        let (mut rows, mut cursor, mut seen) = (vec![], None::<String>, BTreeSet::new());
        for _ in 0..pages.unwrap_or(usize::MAX) {
            let mut query = vec![("scope", "joined"), ("limit", "50")];
            if let Some(cursor) = cursor.as_deref() {
                query.push(("cursor", cursor));
            }
            let mut page = self.fetch(CHANNELS, &query, false).await?;
            rows.append(page["data"].as_array_mut().ok_or(ERROR)?);
            cursor = next_cursor(&mut seen, &page["next_cursor"])?;
            if cursor.is_none() { break; }
        }
        Ok(rows)
    }

    /// Threads of a project: the first page has the head of every section.
    pub(super) async fn threads(&self, id: &str) -> Result<Vec<Value>, Fault> {
        self.thread_pages(id, Some(PAGES)).await
    }

    async fn thread_pages(&self, id: &str, pages: Option<usize>) -> Result<Vec<Value>, Fault> {
        let path = format!("{CHANNELS}/{id}/threads");
        let mut first = self.fetch(&path, &[("limit", "100")], false).await?;
        let mut rows = vec![];
        for section in first["sections"].as_array_mut().ok_or(ERROR)? {
            let status = section["status"].as_str().unwrap_or_default().to_owned();
            rows.append(section["data"].as_array_mut().unwrap_or(&mut vec![]));
            let mut seen = BTreeSet::new();
            let mut cursor = next_cursor(&mut seen, &section["next_cursor"])?;
            for _ in 0..pages.unwrap_or(usize::MAX) {
                let Some(next) = cursor.take() else { break };
                let query = [("limit", "100"), ("status", status.as_str()), ("cursor", next.as_str())];
                let mut page = self.fetch(&path, &query, false).await?;
                let section = page["sections"].as_array_mut().ok_or(ERROR)?.iter_mut()
                    .find(|section| section["status"].as_str() == Some(status.as_str())).ok_or(ERROR)?;
                rows.append(section["data"].as_array_mut().ok_or(ERROR)?);
                cursor = next_cursor(&mut seen, &section["next_cursor"])?;
            }
        }
        Ok(rows)
    }

    /// One channel with its threads, and the channels it talks about.
    async fn explore(&self, channel: Value, pages: Option<usize>) -> (Vec<Value>, String) {
        let id = channel["id"].as_str().unwrap_or_default().to_owned();
        // Duet has no separate thread list: only its timeline supplies thread roots.
        // A catalog of Duet threads must reach the end of the timeline. A project has its own thread list.
        let timeline_pages = if duet(&channel) { pages } else { Some(1) };
        let talk = self.talk(&format!("{CHANNELS}/{id}/timeline"), usize::MAX, timeline_pages).await.unwrap_or_default();
        let threads = if duet(&channel) {
            talk.iter().filter(|row| row["has_thread"] == true).cloned().collect()
        } else {
            self.thread_pages(&id, pages).await.unwrap_or_default()
        };
        // The first events of a room's session introduce the rooms around it.
        let events = match session_id(&channel["channel_session_id"]) {
            Some(session) => {
                self.fetch(&format!("{session}/events"), &[("limit", "100")], false).await.unwrap_or_default()
            }
            None => Value::Null,
        };
        let running = threads.iter().any(|thread| thread["thread_any_session_working"] == true) && duet(&channel);
        let rows = channel_row(&channel, running).into_iter();
        let rows = rows.chain(threads.iter().filter_map(|thread| thread_row(&channel, thread))).collect();
        (rows, format!("{} {} {events}", Value::Array(talk), Value::Array(threads)))
    }

    /// Everything this account can open: its list, then what that leads to.
    async fn discover(&self, mut seeds: BTreeSet<String>) -> Result<Vec<Value>, Fault> {
        let file = self.rooms.as_deref();
        let listed = self.joined_pages(None).await?;
        let mut known: BTreeSet<_> = listed.iter().filter_map(|c| c["id"].as_str().map(str::to_owned)).collect();
        seeds.extend(recall(file));
        let unlisted: Vec<_> = seeds.into_iter().filter(|id| known.insert(id.clone())).collect();
        let open = |ids: Vec<String>| async move {
            let found = stream::iter(ids).map(|id| async move { self.channel(&id).await.ok() }).buffer_unordered(4);
            found.filter_map(|channel| async { channel }).collect::<Vec<_>>().await
        };
        let mut next = listed;
        let opened = open(unlisted).await;
        let mut rooms: BTreeSet<_> = opened.iter().filter_map(|c| c["id"].as_str().map(str::to_owned)).collect();
        next.extend(opened);
        let mut rows = vec![];
        while !next.is_empty() {
            let live = next.into_iter().filter(|channel| channel["archived_at"].is_null());
            let explored: Vec<_> = stream::iter(live).map(|c| self.explore(c, None)).buffer_unordered(4).collect().await;
            let mut names = BTreeSet::new();
            for (found, text) in explored {
                rows.extend(found);
                names.extend(mentioned(&text, &known));
            }
            known.extend(names.iter().cloned());
            // Another account's channel is mentioned here too, but does not open.
            next = open(names.into_iter().collect()).await;
            rooms.extend(next.iter().filter_map(|c| c["id"].as_str().map(str::to_owned)));
        }
        remember(file, &rooms);
        Ok(rows)
    }

    /// The catalog as it is now; a stale one is renewed behind the answer.
    pub(super) async fn catalog(&self, account: &Path, own: &[Value]) -> Vec<Value> {
        let entry = locked(&CATALOGS).entry((self.api.clone(), account.into())).or_default().clone();
        let now = Instant::now();
        let (renew, empty) = {
            let mut catalog = locked(&entry);
            let renew = due(catalog.looking, catalog.attempted, now);
            if renew {
                catalog.attempted = Some(now);
                catalog.looking = true;
            }
            (renew, catalog.rows.is_empty())
        };
        if renew {
            let (web, entry) = (self.clone(), entry.clone());
            let seeds = session_room_seeds(own);
            let look = Look(entry.clone());
            let task = tokio::spawn(async move {
                let _look = look;
                // A failed look keeps what the last good one saw.
                if let Ok(rows) = web.discover(seeds).await {
                    locked(&entry).rows = rows;
                }
            });
            if empty {
                let _ = tokio::time::timeout(FIRST, task).await;
            }
        }
        locked(&entry).rows.clone()
    }

    pub(super) async fn channel_call(&self, at: Address, call: &Call) -> Result<Value, Fault> {
        let (Address::Channel(id) | Address::Thread { channel: id, .. }) = &at;
        let (path, newest_first) = place(&at);
        let limit = call.params.limit.unwrap_or(u32::MAX) as usize;
        let enough = if newest_first { limit } else { usize::MAX };
        match (call.method(), &at) {
            ("getSession", Address::Channel(_)) => {
                let row = channel_row(&self.channel(id).await?, false).ok_or(ERROR)?;
                remember(self.rooms.as_deref(), &BTreeSet::from([id.clone()]));
                Ok(row)
            }
            ("getSession", Address::Thread { message, .. }) => {
                let channel = self.channel(id).await?;
                let talk = self.talk(&path, 1, Some(1)).await?;
                let first = talk.iter().find(|row| row["id"] == message.as_str()).ok_or(ERROR)?;
                // Asked for by its message, it answers by its message.
                let mut row = thread_row(&channel, first).ok_or(ERROR)?;
                row["id"] = json!(message);
                Ok(row)
            }
            ("getParent", Address::Thread { .. }) => channel_row(&self.channel(id).await?, false).ok_or(ERROR),
            ("listChildren", Address::Channel(_)) => {
                let (rows, _) = self.explore(self.channel(id).await?, Some(PAGES)).await;
                Ok(Value::Array(rows.into_iter().skip(1).collect()))
            }
            ("getSessionMessages", _) => {
                Ok(Value::Array(messages(self.talk(&path, enough, Some(PAGES)).await?, limit)))
            }
            ("getTranscript", _) => Ok(transcript(&messages(self.talk(&path, enough, Some(PAGES)).await?, usize::MAX))),
            ("getRawTranscript", _) => {
                let id = call.params.id.as_deref().unwrap_or_default();
                Ok(web_raw(id, &messages(self.talk(&path, enough, Some(PAGES)).await?, usize::MAX)))
            }
            _ => Ok(Value::Null),
        }
    }
}

#[cfg(test)]
#[path = "channels_tests.rs"]
mod tests;
