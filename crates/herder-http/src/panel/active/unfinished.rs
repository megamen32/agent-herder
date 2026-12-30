//! `GET /api/unfinished`: work that was started and not finished, over every harness.
//! The list is read when the page asks for it and kept for a short time; nothing sweeps
//! in the background and nothing here can resume a session. A harness that cannot be read
//! keeps its last good rows and is named in `degraded`; the others stay on the screen.
use super::{Panel, now_ms};
use axum::{Extension, Json, Router, extract::State, routing::get};
use herder::{
    adapters::{
        chatgpt::unfinished as chatgpt,
        unfinished::{self, Source},
    },
    domain::unfinished::{Failed, Good, Unfinished, newest_first, row, settle},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const FRESH: Duration = Duration::from_secs(60);
const READ_LIMIT: Duration = Duration::from_secs(5);
const CHATGPT: &str = "chatgpt";

type Read = Result<Vec<Unfinished>, &'static str>;

#[derive(Default)]
struct Cache {
    /// The last good rows of each harness and when they were read.
    good: Good,
    answer: Option<(Instant, Value)>,
}

pub(super) struct Reader {
    sources: Vec<Arc<Source>>,
    cache: Mutex<Cache>,
}

impl Reader {
    fn new(sources: Vec<Source>) -> Arc<Self> {
        Arc::new(Self {
            sources: sources.into_iter().map(Arc::new).collect(),
            cache: Mutex::default(),
        })
    }
}

/// The answer without the sessions that work right now.
fn body(good: &Good, busy: &HashSet<(String, String)>, degraded: Vec<Failed>, now_ms: i64) -> Value {
    let rows = good
        .values()
        .flat_map(|(_, rows)| rows.iter().cloned())
        .filter(|r| !busy.contains(&(r.harness.clone(), r.id.clone())))
        .collect();
    let items: Vec<_> = newest_first(rows).into_iter().map(|row| {
        let link = (row.harness != "openchamber").then(|| herder::session_link::session_link(
            "", &row.harness, &row.id, herder::session_link::SessionRoute::Native { id: &row.id, host: None },
        )).flatten();
        let mut value = json!(row);
        value["link"] = json!(link);
        value
    }).collect();
    json!({"items": items, "degraded": degraded, "readAtMs": now_ms})
}

/// The sessions of the panel's list that run or wait for an answer.
fn busy(rows: &[Value]) -> HashSet<(String, String)> {
    rows.iter()
        .filter(|r| r["status"].as_str().is_some_and(super::is_working))
        .filter_map(|r| Some((r["harness"].as_str()?.to_owned(), r["id"].as_str()?.to_owned())))
        .collect()
}

async fn local(source: Arc<Source>) -> (&'static str, Read) {
    let harness = source.harness;
    let read = tokio::task::spawn_blocking(move || source.read());
    let read = match tokio::time::timeout(READ_LIMIT, read).await {
        Ok(Ok(read)) => read,
        Ok(Err(_)) => Err("worker_failed"),
        Err(_) => Err("timeout"),
    };
    (harness, read)
}

async fn autopilot(panel: &Panel) -> (&'static str, Read) {
    let state = panel.call("workflow_state_list", json!({"name": chatgpt::WORKFLOW}));
    let read = match tokio::time::timeout(READ_LIMIT, state).await {
        Ok(Ok(state)) => chatgpt::from_state(&state)
            .map(|found| found.into_iter().filter_map(|e| row(CHATGPT, e)).collect()),
        Ok(Err(_)) => Err("state_unavailable"),
        Err(_) => Err("timeout"),
    };
    (CHATGPT, read)
}

async fn list(State(panel): State<Panel>, Extension(reader): Extension<Arc<Reader>>) -> Json<Value> {
    // Requests that arrive during a read wait for it instead of starting their own.
    let mut cache = reader.cache.lock().await;
    if let Some((at, answer)) = &cache.answer
        && at.elapsed() < FRESH
    {
        return Json(answer.clone());
    }
    let locals = futures_util::future::join_all(reader.sources.iter().cloned().map(local));
    let (mut reads, chats, listing) = tokio::join!(locals, autopilot(&panel), panel.listing());
    reads.push(chats);
    let now = now_ms();
    let degraded = settle(&mut cache.good, reads, now);
    let answer = body(&cache.good, &busy(&listing.rows), degraded, now);
    cache.answer = Some((Instant::now(), answer.clone()));
    Json(answer)
}

fn routes_with(sources: Vec<Source>) -> Router<Panel> {
    Router::new()
        .route("/api/unfinished", get(list))
        .layer(Extension(Reader::new(sources)))
}

pub(super) fn routes() -> Router<Panel> {
    routes_with(std::env::home_dir().map(|home| unfinished::local(&home)).unwrap_or_default())
}

#[cfg(test)]
mod tests;
