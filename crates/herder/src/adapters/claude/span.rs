//! What claude.ai sessions did in a span of time.
//!
//! A session is served from its newest event. Its cursor is the number of an event, so the span is
//! found by halving, and only its own pages are read. A read goes on behind the answer when it is
//! slow, and the past is kept: the same hours are never asked for twice.
use super::channels::{Address, address, messages, place};
use super::native::{message, unspoken};
use super::times::said_at;
use super::web::{ERROR, Web, web_id};
use crate::adapters::{
    ahap_contract::HistoryOptions,
    ahap_dispatch::{Call, Fault},
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};
use tokio::time::Instant;

/// An answer waits this long; the owner has 20 s for all of its own.
pub(super) const WAIT: Duration = Duration::from_secs(9);
/// One session may not hold a place forever.
const READ: Duration = Duration::from_secs(120);
const AT_ONCE: usize = 4;
const PAGES: usize = 200;
/// Halving stops when a couple of pages are left to look through.
const NEAR: i64 = 200;
const TEXT: usize = 16 * 1024;
const TOOL_TEXT: usize = 4 * 1024;
/// Room in one frame to the owner, which takes 4 MiB.
const FRAME: usize = 2 * 1024 * 1024;
const KEPT: usize = 64 * 1024 * 1024;
/// A failed read, or one of hours that still go on, is good for this long.
const FRESH: Duration = Duration::from_secs(60);

type Entries = Arc<Vec<Value>>;
type Key = (String, String, i64, i64);

#[derive(Clone, Copy)]
struct Span {
    from: i64,
    to: i64,
}

enum Read {
    Running,
    Done { entries: Option<Entries>, until: Option<Instant> },
}
static READS: LazyLock<Mutex<HashMap<Key, Read>>> = LazyLock::new(Mutex::default);

fn reads() -> std::sync::MutexGuard<'static, HashMap<Key, Read>> {
    READS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Pure: the event to look at next, or nothing when the place is found.
fn probe(low: i64, high: i64) -> Option<i64> {
    (high - low > NEAR).then(|| low + (high - low) / 2)
}

fn time(event: &Value) -> Option<i64> {
    Some(chrono::DateTime::parse_from_rfc3339(&said_at(event)?).ok()?.timestamp_millis())
}

fn sequence(event: &Value) -> Option<i64> {
    event["sequence_num"].as_str()?.parse().ok()
}

fn clip(text: &str, limit: usize) -> &str {
    &text[..text.floor_char_boundary(limit)]
}

/// Pure: what one event says and which tools it calls, oldest first.
fn entries(id: &str, event: &Value) -> Vec<Value> {
    let Some(at) = time(event) else { return Vec::new() };
    let row = |role: &str, text: &str, limit| json!({"id":id,"atMs":at,"role":role,"text":clip(text, limit)});
    let said = message(event["payload"].clone(), id, 0);
    let said = said.iter().filter_map(|m| Some(row(m["role"].as_str()?, m["text"].as_str()?, TEXT)));
    let tools = unspoken(&event["payload"]).map(|(name, input)| row("tool", &format!("{name} {input}"), TOOL_TEXT));
    said.chain(tools).collect()
}

struct Page {
    events: Vec<Value>,
    next: Option<String>,
}

impl Web {
    async fn page(&self, path: &str, cursor: Option<&str>, limit: &str) -> Result<Page, Fault> {
        let mut query = vec![("limit", limit), ("sort_order", "desc")];
        query.extend(cursor.map(|cursor| ("cursor", cursor)));
        let mut page = self.fetch(path, &query, false).await?;
        let next = match &page["next_cursor"] {
            Value::String(next) if !next.is_empty() => Some(next.clone()),
            Value::Number(next) => Some(next.to_string()),
            _ => None,
        };
        Ok(Page { events: std::mem::take(page["data"].as_array_mut().ok_or(ERROR)?), next })
    }

    /// A cursor close above the end of the span, or the one given when cursors are not event numbers.
    async fn near(&self, path: &str, cursor: String, to: i64) -> Result<String, Fault> {
        let Ok(mut high) = cursor.parse::<i64>() else { return Ok(cursor) };
        let mut low = 0;
        while let Some(middle) = probe(low, high) {
            let page = self.page(path, Some(&middle.to_string()), "10").await?;
            match page.events.first() {
                None => low = middle,
                Some(event) if sequence(event).is_none_or(|n| n > middle || n < middle - NEAR) => break,
                Some(event) if time(event).is_none_or(|at| at >= to) => high = middle,
                Some(_) => low = middle,
            }
        }
        Ok(high.to_string())
    }

    async fn session_span(&self, id: &str, span: Span) -> Result<Vec<Value>, Fault> {
        let path = format!("../code/sessions/{}/events", id.replacen("session_", "cse_", 1));
        let (mut found, mut cursor) = (vec![], None::<String>);
        for turn in 0..PAGES {
            // A page of long events may not fit where a shorter one does.
            let page = match self.page(&path, cursor.as_deref(), "100").await {
                Ok(page) => page,
                Err(_) => self.page(&path, cursor.as_deref(), "10").await?,
            };
            let oldest = page.events.iter().rev().find_map(time);
            found.extend(page.events.into_iter().filter(|e| time(e).is_some_and(|at| (span.from..span.to).contains(&at))));
            let Some(next) = page.next.filter(|_| oldest.is_none_or(|at| at >= span.from)) else {
                return Ok(found.iter().rev().flat_map(|event| entries(id, event)).collect());
            };
            let far = turn == 0 && oldest.is_some_and(|at| at >= span.to);
            cursor = Some(if far { self.near(&path, next, span.to).await? } else { next });
        }
        Err(ERROR)
    }

    async fn channel_span(&self, id: &str, at: Address, span: Span) -> Result<Vec<Value>, Fault> {
        let (path, newest_first) = place(&at);
        let (mut rows, mut cursor) = (vec![], None::<String>);
        for _ in 0..PAGES {
            let mut query = vec![("limit", "100")];
            query.extend(cursor.as_deref().map(|cursor| ("cursor", cursor)));
            let mut page = self.fetch(&path, &query, false).await?;
            let data = page["data"].as_array_mut().ok_or(ERROR)?;
            let passed = newest_first && data.iter().rev().find_map(time).is_some_and(|at| at < span.from);
            rows.extend(data.drain(..).filter(|row| time(row).is_some_and(|at| (span.from..span.to).contains(&at))));
            cursor = page["next_cursor"].as_str().filter(|next| !next.is_empty() && !passed).map(str::to_owned);
            if cursor.is_none() {
                let said = messages(rows, usize::MAX);
                let entry = |m: &Value| {
                    let at = chrono::DateTime::parse_from_rfc3339(m["timestamp"].as_str()?).ok()?.timestamp_millis();
                    Some(json!({"id":id,"atMs":at,"role":m["role"],"text":clip(m["text"].as_str()?, TEXT)}))
                };
                return Ok(said.iter().filter_map(entry).collect());
            }
        }
        Err(ERROR)
    }

    async fn span(&self, id: &str, span: Span) -> Result<Vec<Value>, Fault> {
        match address(id) {
            Some(at) => self.channel_span(id, at, span).await,
            None if web_id(id) => self.session_span(id, span).await,
            None => Err(ERROR),
        }
    }
}

/// The first account that opens the session owns it.
async fn owned(webs: &[Web], id: &str, span: Span) -> Option<Entries> {
    for web in webs {
        if let Ok(Ok(entries)) = tokio::time::timeout(READ, web.span(id, span)).await {
            return Some(Arc::new(entries));
        }
    }
    None
}

fn size(entries: &[Value]) -> usize {
    entries.iter().map(|entry| entry["text"].as_str().map_or(0, str::len) + 100).sum()
}

fn keep(key: Key, entries: Option<Entries>, until: Option<Instant>) {
    let mut reads = reads();
    let kept: usize = reads.values().map(|read| if let Read::Done { entries: Some(e), .. } = read { size(e) } else { 0 }).sum();
    if kept > KEPT {
        reads.retain(|_, read| matches!(read, Read::Running));
    }
    reads.insert(key, Read::Done { entries, until });
}

/// Pure: as much as fits in one frame, from where the last answer ended in each session. One that goes
/// on is named in `next` with the number of its entries given so far.
fn answer(done: &[(String, Option<Entries>)], after: &BTreeMap<String, u64>, room: usize) -> Value {
    let (mut found, mut read, mut pending, mut next, mut used) = (vec![], vec![], vec![], json!({}), 0);
    for (id, entries) in done {
        let Some(entries) = entries else {
            pending.push(id);
            continue;
        };
        let start = after.get(id).map_or(0, |n| *n as usize).min(entries.len());
        let fit = entries[start..].iter().take_while(|entry| {
            used += entry.to_string().len() + 1;
            used <= room
        });
        let before = found.len();
        found.extend(fit.cloned());
        let given = start + found.len() - before;
        if given == entries.len() {
            read.push(id);
        } else {
            pending.push(id);
            next[id] = json!(given);
        }
    }
    json!({"entries":found,"read":read,"pending":pending,"next":next})
}

/// Reads the named sessions, waiting for them no longer than `wait`.
pub(super) async fn history(webs: &[Web], call: &Call, wait: Duration) -> Result<Value, Fault> {
    let options = call.params.options.clone().unwrap_or_default();
    let HistoryOptions { ids, from_ms: from, to_ms: to, after } = serde_json::from_value(options).map_err(|_| ERROR)?;
    let span = Span { from, to };
    let api = webs.first().map(|web| web.api.clone()).ok_or(ERROR)?;
    let key = |id: &str| (api.clone(), id.to_owned(), from, to);
    let fresh: Vec<_> = {
        let (mut reads, now) = (reads(), Instant::now());
        reads.retain(|_, read| !matches!(read, Read::Done { until: Some(until), .. } if *until <= now));
        let fresh: Vec<_> = ids.iter().filter(|id| !reads.contains_key(&key(id))).cloned().collect();
        reads.extend(fresh.iter().map(|id| (key(id), Read::Running)));
        fresh
    };
    let work: Vec<_> = fresh.into_iter().map(|id| (key(&id), id)).collect();
    let (accounts, past) = (webs.to_vec(), to <= chrono::Utc::now().timestamp_millis());
    let reading = tokio::spawn(async move {
        let accounts = &accounts;
        stream::iter(work)
            .for_each_concurrent(AT_ONCE, |(key, id)| async move {
                let entries = owned(accounts, &id, span).await;
                let until = (!past || entries.is_none()).then(|| Instant::now() + FRESH);
                keep(key, entries, until);
            })
            .await;
    });
    let end = Instant::now() + wait;
    let running = || {
        let reads = reads();
        ids.iter().any(|id| matches!(reads.get(&key(id)), Some(Read::Running)))
    };
    while running() && Instant::now() < end {
        // Another question may be reading the same sessions, so its own task is not enough to wait for.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(reading);
    let reads = reads();
    let done: Vec<_> = ids
        .iter()
        .filter_map(|id| match reads.get(&key(id)) {
            Some(Read::Done { entries: None, .. }) => None,
            Some(Read::Done { entries, .. }) => Some((id.clone(), entries.clone())),
            _ => Some((id.clone(), None)),
        })
        .collect();
    Ok(answer(&done, &after.unwrap_or_default(), FRAME))
}

#[cfg(test)]
#[path = "span_tests.rs"]
mod tests;
