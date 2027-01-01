//! Brings `model_results` its inputs: the asks of the hand-out from the live
//! workflow runs and, bit by bit from a saved offset, from the file of finished
//! runs; the sizes from the item events; the prices from the reader of
//! «Сколько стоили дела».

use super::channel::Size;
use super::channel_store::ChannelStore;
use super::model_results::{Dispatch, Said, Sized, attempts, dispatches, finished_medium_costs, table_with_costs};
#[path = "model_result_costs.rs"]
mod costs;
use crate::application::automation_jobs::{JobRecord, JobRegistry};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::Path,
};

/// One request reads at most this much of the file of finished runs; the next goes on.
const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Bumped when the meaning of the saved asks changes: a cursor of another
/// reading is dropped and the finished runs are read again from the start.
/// 4: keep work receipt and role alongside the separately tracked answering model.
const READING: u32 = 4;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Cursor {
    reading: u32,
    offset: u64,
    runs: BTreeMap<String, Vec<Dispatch>>,
}

fn asks_of(job: &JobRecord) -> Vec<Dispatch> {
    if job.kind != "workflow" {
        return Vec::new();
    }
    let ended = job.state.terminal();
    let has = |v: &&Value| v["dispatch"].is_object();
    let saved = if ended { job.metadata.as_ref().filter(has).or(job.result.as_ref().filter(has)) } else { job.result.as_ref().filter(has) };
    // A finished hand-out run returns `[{id, outcome}]`: how each of its items ended.
    let finals = job.result.as_ref().filter(|_| ended);
    saved.map(|saved| dispatches(&job.id, saved, finals, ended)).unwrap_or_default()
}

/// New complete lines of the history from the saved offset; false when more is left.
fn read_history(path: &Path, cursor: &mut Cursor) -> std::io::Result<bool> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };
    let size = file.metadata()?.len();
    if size < cursor.offset {
        *cursor = Cursor { reading: READING, ..Cursor::default() };
    }
    file.seek(SeekFrom::Start(cursor.offset))?;
    let mut reader = BufReader::with_capacity(1 << 16, file);
    let (mut line, mut read) = (Vec::new(), 0u64);
    while read < MAX_BYTES {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)? as u64;
        if line.last() != Some(&b'\n') {
            return Ok(true);
        }
        // The last line of a job wins; lines without an ask of the hand-out are skipped unparsed.
        if (line.windows(13).any(|w| w == b"hand_out_item") || line.windows(10).any(|w| w == b"dotSession"))
            && let Ok(job) = serde_json::from_slice::<JobRecord>(&line)
        {
            let asks = asks_of(&job);
            if asks.is_empty() {
                cursor.runs.remove(&job.id);
            } else {
                cursor.runs.insert(job.id, asks);
            }
        }
        cursor.offset += n;
        read += n;
    }
    Ok(cursor.offset >= size)
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    at: Option<String>,
    size: Option<Size>,
}

fn sizes_of(store: &ChannelStore, topic: &str, items: &BTreeSet<String>) -> Vec<Sized> {
    let Some(path) = store.topic_path(topic) else { return Vec::new() };
    let Ok(file) = fs::File::open(path) else { return Vec::new() };
    let mut out = Vec::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if !line.contains("\"size\"") {
            continue;
        }
        let Ok(Event { kind: Some(kind), id: Some(id), at: Some(at), size: Some(size) }) = serde_json::from_str(&line) else { continue };
        let id = id.trim().to_lowercase();
        let Ok(at) = chrono::DateTime::parse_from_rfc3339(&at) else { continue };
        if kind == "task" && items.contains(&id) {
            out.push(Sized { topic: topic.into(), item: id, at_ms: at.timestamp_millis().max(0) as u64, size });
        }
    }
    out
}

/// How often each model solved an item of each size at the first try, and how often not.
pub fn tried(store: &ChannelStore, jobs: &JobRegistry) -> BTreeMap<(String, Size), (u32, u32)> {
    let (asks, sizes, _) = inputs(store, jobs);
    super::model_results::tried(&attempts(&asks, &sizes))
}

/// Every try there is, with what could not be read.
pub(super) fn recorded(store: &ChannelStore, jobs: &JobRegistry) -> (Vec<Dispatch>, Vec<std::sync::Arc<JobRecord>>, Vec<&'static str>) {
    let mut issues = Vec::new();
    let file = store.root().join("model-results.json");
    let lock = fs::OpenOptions::new().create(true).append(true).open(store.root().join("model-results.lock"));
    let locked = lock.as_ref().is_ok_and(|lock| lock.try_lock().is_ok());
    let mut cursor: Cursor = fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice::<Cursor>(&b).ok())
        .filter(|cursor| cursor.reading == READING)
        .unwrap_or(Cursor { reading: READING, ..Cursor::default() });
    if locked {
        match read_history(&jobs.history_path(), &mut cursor) {
            Ok(true) => {}
            Ok(false) => issues.push("Прочитаны не все завершённые запуски, «Обновить» читает дальше."),
            Err(_) => issues.push("Завершённые запуски не прочитались."),
        }
        crate::adapters::worker_usage::save(&file, &json!(cursor));
    } else {
        issues.push("История запусков в это время обновляется или недоступна.");
    }
    let mut runs = cursor.runs;
    let live = jobs.live().unwrap_or_else(|_| {
        issues.push("Идущие запуски не прочитались.");
        Vec::new()
    });
    runs.extend(live.iter().map(|job| (job.id.clone(), asks_of(job))));
    let asks = runs.into_values().flatten().collect();
    (asks, live, issues)
}

/// Include recent finished runs immediately while the bounded, shared
/// cost/work cursor catches up with older history.
pub(super) fn work_records(store: &ChannelStore, jobs: &JobRegistry, now_ms: i64) ->
    (Vec<Dispatch>, Vec<std::sync::Arc<JobRecord>>, Vec<&'static str>)
{
    use crate::application::automation_jobs::Newest;
    let (asks, mut live, mut issues) = recorded(store, jobs);
    let cutoff = u64::try_from(now_ms).unwrap_or_default().saturating_sub(48 * 60 * 60 * 1000);
    let recent = jobs.newest_in_time(
        Newest::Updated,
        64,
        |_, updated| updated >= cutoff,
        true,
        Default::default(),
        |job| {
            job.kind == "workflow"
                && job.metadata.as_ref().and_then(|m| m["workflow_name"].as_str())
                    .is_some_and(|name| matches!(name, "hand-out" | "merge-green"))
        },
    );
    let mut by_run = BTreeMap::<String, Vec<Dispatch>>::new();
    for ask in asks {
        by_run.entry(ask.run.clone()).or_default().push(ask);
    }
    match recent {
        Ok(recent) => {
            let known: BTreeSet<_> = live.iter().map(|job| job.id.clone()).collect();
            for job in recent.into_iter().filter(|job| !known.contains(&job.id)) {
                by_run.insert(job.id.clone(), asks_of(&job));
                live.push(job);
            }
        }
        Err(_) => issues.push("Недавние завершённые запуски не прочитались."),
    }
    (by_run.into_values().flatten().collect(), live, issues)
}

/// Load attempts without pricing them, so hand-out never has to read usage history.
fn inputs(store: &ChannelStore, jobs: &JobRegistry) -> (Vec<Dispatch>, Vec<Sized>, Vec<&'static str>) {
    let (mut asks, _, issues) = recorded(store, jobs);
    asks.retain(|ask| !ask.model.is_empty());
    let mut items = BTreeMap::<String, BTreeSet<String>>::new();
    for ask in &mut asks {
        ask.item = ask.item.trim().to_lowercase();
        items.entry(ask.topic.clone()).or_default().insert(ask.item.clone());
    }
    let sizes: Vec<Sized> = items.iter().flat_map(|(topic, ids)| sizes_of(store, topic, ids)).collect();
    (asks, sizes, issues)
}

/// The table of results per model, with what could not be read.
pub fn read(store: &ChannelStore, jobs: &JobRegistry) -> Value {
    let (mut asks, sizes, mut issues) = inputs(store, jobs);
    let sessions: Vec<String> = asks.iter().filter(|ask| ask.said != Said::Waiting)
        .filter_map(|ask| ask.session.clone()).collect::<BTreeSet<_>>().into_iter().collect();
    let report = if sessions.is_empty() { json!({}) } else { crate::adapters::worker_usage::jobs::for_sessions(store, &sessions) };
    if report["error"].is_string() {
        issues.push("Цены сейчас не прочитались, попробуйте «Обновить».");
    }
    let costs = costs::Costs::from(&report);
    for ask in &mut asks {
        costs.attribute_legacy_ask(ask);
    }
    let rows = attempts(&asks, &sizes);
    let routes = std::cell::OnceCell::new();
    let price = |session: &str, model: &str| {
        let routes = routes.get_or_init(crate::adapters::worker_usage::Routes::read);
        costs.price(session, model, &routes.resolve(model).1)
    };
    let medium = report["fromUtc"].as_u64().and_then(|seconds| seconds.checked_mul(1000))
        .map(|from_ms| {
            let prices = crate::adapters::worker_usage::load(&store.root().join("worker-prices.json"));
            finished_medium_costs(&rows, from_ms, &prices, &price)
        })
        .unwrap_or_default();
    json!({
        "cells": table_with_costs(&rows, &price).cells,
        "finishedMediumUsd": medium,
        "issues": issues,
    })
}
