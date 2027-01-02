//! Brings `model_results` its inputs: the asks of the hand-out from the live
//! workflow runs and, bit by bit from a saved offset, from the file of finished
//! runs; the sizes from the item events; the prices from the reader of
//! «Сколько стоили дела».

use super::channel::Size;
use super::channel_store::ChannelStore;
use super::model_results::{Dispatch, Outcome, Row, Said, Sized, attempts, dispatches, finished_medium_costs, table_with_costs};
use super::worker_models::levels::{BenchRow, Quality};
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
/// 3: retain the answering model separately from the requested model.
const READING: u32 = 3;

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
        if line.windows(13).any(|w| w == b"hand_out_item")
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

/// Load attempts without pricing them, so hand-out never has to read usage history.
fn inputs(store: &ChannelStore, jobs: &JobRegistry) -> (Vec<Dispatch>, Vec<Sized>, Vec<&'static str>) {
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
    }
    let mut runs = cursor.runs;
    match jobs.live() {
        Ok(live) => runs.extend(live.iter().map(|job| (job.id.clone(), asks_of(job)))),
        Err(_) => issues.push("Идущие запуски не прочитались."),
    }
    let mut asks: Vec<Dispatch> = runs.into_values().flatten().collect();
    let mut items = BTreeMap::<String, BTreeSet<String>>::new();
    for ask in &mut asks {
        ask.item = ask.item.trim().to_lowercase();
        items.entry(ask.topic.clone()).or_default().insert(ask.item.clone());
    }
    let sizes: Vec<Sized> = items.iter().flat_map(|(topic, ids)| sizes_of(store, topic, ids)).collect();
    (asks, sizes, issues)
}

fn bench_rows(rows: Vec<Row>) -> Vec<BenchRow> {
    let mut by_effort = BTreeMap::<_, Quality>::new();
    for row in rows.into_iter().filter(|row| row.outcome != Outcome::Cut) {
        let quality = by_effort.entry((row.model, row.size, row.effort)).or_default();
        quality.samples = quality.samples.saturating_add(1);
        if matches!(row.outcome, Outcome::First | Outcome::Repaired) {
            quality.finished = quality.finished.saturating_add(1);
        }
    }
    by_effort.into_iter().map(|((model, size, effort), quality)| BenchRow { model, size, effort, quality }).collect()
}

#[cfg(test)]
mod quality_tests {
    use super::*;

    #[test]
    fn attempts_are_counted_by_effort_and_cut_attempts_are_ignored() {
        let row = |effort: Option<&str>, outcome| Row {
            model: "p/m".into(), effort: effort.map(str::to_owned), size: Size::M,
            outcome, minutes: None, sessions: vec![], started_ms: 0, has_all_sessions: false,
        };
        let rows = bench_rows(vec![
            row(None, Outcome::First), row(Some("high"), Outcome::Repaired),
            row(Some("high"), Outcome::GivenOn), row(Some("high"), Outcome::Cut),
        ]);
        let counts: Vec<_> = rows.iter().map(|row| (row.effort.as_deref(), row.quality.samples, row.quality.finished)).collect();
        assert_eq!(counts, [(None, 1, 1), (Some("high"), 2, 1)]);
    }
}

const QUALITY_FILE: &str = "model-results-quality.json";

pub(super) fn cached_quality(root: &Path) -> Vec<BenchRow> {
    serde_json::from_value(crate::adapters::worker_usage::load(&root.join(QUALITY_FILE))).unwrap_or_default()
}

/// Refresh at most hourly on the start path, without fetching prices or plans.
/// The results page and the start path share the same bounded history reader.
pub(super) fn quality(store: &ChannelStore, jobs: Option<&JobRegistry>) -> Vec<BenchRow> {
    use crate::adapters::worker_usage::{fresh, save};
    let root = store.root();
    let file = root.join(QUALITY_FILE);
    let Some(jobs) = jobs.filter(|_| !fresh(&file, 3600)) else { return cached_quality(root); };
    let lock = fs::OpenOptions::new().create(true).append(true).open(root.join("model-results-quality.lock"));
    let Ok(lock) = lock else { return cached_quality(root); };
    if lock.try_lock().is_err() || fresh(&file, 3600) { return cached_quality(root); }
    let (asks, sizes, _) = inputs(store, jobs);
    let summary = bench_rows(attempts(&asks, &sizes));
    save(&file, &json!(summary));
    summary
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
