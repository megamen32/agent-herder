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
    #[serde(rename = "kind")]
    work_kind: Option<String>,
}

fn sizes_of(store: &ChannelStore, topic: &str, items: &BTreeSet<String>) -> Vec<Sized> {
    let Some(path) = store.topic_path(topic) else { return Vec::new() };
    let Ok(file) = fs::File::open(path) else { return Vec::new() };
    size_events(topic, items, BufReader::new(file).lines().map_while(Result::ok))
}

/// Fold serialized task events (including partial updates) without reading files.
fn size_events(topic: &str, items: &BTreeSet<String>, lines: impl IntoIterator<Item = String>) -> Vec<Sized> {
    let mut out = Vec::new();
    let mut last = BTreeMap::<String, (Option<Size>, super::model_figures::Kind)>::new();
    for line in lines {
        if !line.contains("\"size\"") && !line.contains("\"kind\"") {
            continue;
        }
        let Ok(Event { kind: Some(kind), id: Some(id), at: Some(at), size, work_kind }) = serde_json::from_str(&line) else { continue };
        let id = id.trim().to_lowercase();
        let Ok(at) = chrono::DateTime::parse_from_rfc3339(&at) else { continue };
        if kind != "task" || !items.contains(&id) || (size.is_none() && work_kind.is_none()) {
            continue;
        }
        let previous = last.entry(id.clone()).or_default();
        previous.0 = size.or(previous.0);
        if let Some(kind) = work_kind.as_deref() {
            previous.1 = Some(kind).into();
        }
        if let Some(size) = previous.0 {
            out.push(Sized { kind: previous.1, topic: topic.into(), item: id, at_ms: at.timestamp_millis().max(0) as u64, size });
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
    let prices = crate::adapters::worker_usage::load(&store.root().join("worker-prices.json"));
    let medium = report["fromUtc"].as_u64().and_then(|seconds| seconds.checked_mul(1000))
        .map(|from_ms| finished_medium_costs(&rows, from_ms, &prices, &price))
        .unwrap_or_default();
    let (models, _) = super::worker_models::file::read(store);
    let figures = super::model_figures::export::previews(
        &rows, &report, &prices, &chrono::Utc::now().date_naive().to_string(), crate::VERSION,
        |id| super::worker_models::pick::unqualified(&models, id),
    );
    json!({
        "figures": figures,
        "cells": table_with_costs(&rows, &price).cells,
        "finishedMediumUsd": medium,
        "issues": issues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{channel::{Entry, GoalLine, TaskLine, render_entry}, model_figures::Kind};

    fn task(at: u32, id: &str, size: Option<Size>, kind: Option<&str>) -> String {
        render_entry(&Entry::Task(TaskLine {
            id: id.into(),
            size,
            kind: kind.map(str::to_owned),
            goal: GoalLine {
                from: "fixture".into(),
                at: Some(format!("2027-01-01T00:00:{at:02}Z")),
                ..Default::default()
            },
            ..Default::default()
        }))
    }

    fn case() -> (Vec<String>, BTreeSet<String>, Vec<Sized>) {
        let lines = vec![
            task(1, "A", Some(Size::S), Some("coding")),
            task(2, "different", Some(Size::L), Some("research")),
            "{not json}".into(),
            task(3, "A", None, Some("review")),
            task(4, "A", Some(Size::M), None),
            task(5, "A", None, None),
        ];
        let base = chrono::DateTime::parse_from_rfc3339("2027-01-01T00:00:00Z").unwrap().timestamp_millis() as u64;
        let expected = [(1, Size::S, Kind::Coding), (3, Size::S, Kind::Review), (4, Size::M, Kind::Review)]
            .into_iter().map(|(seconds, size, kind)| Sized {
                topic: "fixture".into(), item: "a".into(), at_ms: base + seconds * 1000, size, kind
            }).collect();
        (lines, ["a".to_owned()].into(), expected)
    }

    #[test]
    fn model_figures_partial_task_events_preserve_size_and_kind() {
        let (lines, ids, expected) = case();
        assert_eq!(size_events("fixture", &ids, lines), expected);
    }

    #[test]
    fn model_figures_reader_uses_canonical_task_events() {
        let (lines, ids, expected) = case();
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        let path = store.topic_path("fixture").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, lines.join("\n") + "\n").unwrap();
        assert_eq!(sizes_of(&store, "fixture", &ids), expected);
    }
}
