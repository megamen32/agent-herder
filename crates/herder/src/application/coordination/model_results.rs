//! What each model really did with the items the hand-out gave it: the table
//! under «Сколько стоили дела». Pure: the reader in `model_results_read`
//! brings the saved runs, the item sizes and the prices of the chats.

use super::channel::Size;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// How one ask of the hand-out ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Said {
    Done,
    NotDone,
    /// Stopped by a herder restart or a used-up limit: not the model's failure.
    Cut,
    /// An error that is not a cut.
    Failed,
    /// No answer yet and the run still goes on.
    Waiting,
}

/// How the item ended in the run of an ask: hand-out goes on after a worker
/// answers (a second try, the next model, the wait for a merge), so the
/// worker's word is not the end. A finished hand-out run returns
/// `[{id, outcome}]`, one entry per item it worked on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    Done,
    NotDone,
    /// `lost`, `unsent`, `gone` or `quota`: not the model's failure.
    Cut,
    /// The run still goes on.
    Pending,
    /// The run is over and saved no outcome for the item (older runs):
    /// the try is read by its last ask.
    #[default]
    Unknown,
}

/// The end of `item` from the returned value of its run.
pub fn end_of(finals: Option<&Value>, ended: bool, item: &str) -> End {
    if !ended {
        return End::Pending;
    }
    let item = item.trim().to_lowercase();
    let entry = finals
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|entry| entry["id"].as_str().is_some_and(|id| id.trim().to_lowercase() == item));
    match entry.and_then(|entry| entry["outcome"].as_str()) {
        // The checks of its PR failed, whatever the worker said.
        Some("done") if entry.is_some_and(|entry| entry["red"] == true) => End::NotDone,
        Some("done") => End::Done,
        Some("not_done") => End::NotDone,
        Some("lost" | "unsent" | "unchecked" | "broken" | "gone" | "quota") => End::Cut,
        _ => End::Unknown,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkRole {
    Worker,
    Repairer,
    Planner,
}

/// Only saved receipts, not an assignee name or a child creation request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkReceipt {
    pub session_ref: String,
    pub role: Option<WorkRole>,
    pub pr: Option<String>,
}

/// One ask of the hand-out, as its workflow run saved it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dispatch {
    pub run: String,
    pub topic: String,
    pub item: String,
    pub model: String,
    #[serde(default)]
    pub actual_model: Option<String>,
    pub at_ms: u64,
    pub answered_ms: Option<u64>,
    pub session: Option<String>,
    pub said: Said,
    #[serde(default)]
    pub end: End,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkReceipt>,
}

/// A size an item got at a moment, from the item events of its topic.
#[derive(Clone, Debug, PartialEq)]
pub struct Sized {
    pub topic: String,
    pub item: String,
    pub at_ms: u64,
    pub size: Size,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    /// Done at the first answer.
    First,
    /// Done after it was asked again on the same model.
    Repaired,
    /// Not done here and given to another model or a bigger size.
    GivenOn,
    NotDone,
    Cut,
}

/// One try of one model on one item at one size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub model: String,
    pub size: Size,
    pub outcome: Outcome,
    pub minutes: Option<f64>,
    pub sessions: Vec<String>,
    pub started_ms: u64,
    pub has_all_sessions: bool,
}

const CUT_WORDS: [&str; 12] = [
    "restart", "shutting down", "shutdown", "interrupted", "limit", "quota", "429", "rate_limit",
    "exhausted", "usage cap", "cancelled", "canceled",
];

/// How an ask ended by its journal entry; `ended` is whether its run is over.
pub fn said(journal: Option<&Value>, ended: bool) -> Said {
    let Some(entry) = journal else {
        // The run stopped without an answer: herder was restarted or the run cancelled.
        return if ended { Said::Cut } else { Said::Waiting };
    };
    let entry = entry.pointer("/settlement/result").unwrap_or(entry);
    if entry["ok"] == false {
        let error = entry["error"].as_str().unwrap_or_default().to_lowercase();
        return if CUT_WORDS.iter().any(|word| error.contains(word)) { Said::Cut } else { Said::Failed };
    }
    match entry["value"]["outcome"].as_str() {
        Some("done") => Said::Done,
        Some("not_done") => Said::NotDone,
        _ => Said::Failed,
    }
}

/// The actual start decisions in the recorded goal_list responses.
pub(crate) fn starts_of(saved: &Value) -> impl Iterator<Item = &Value> {
    saved["journal"].as_object().into_iter().flat_map(|journal| journal.values()).flat_map(|entry| {
        let row = entry.pointer("/settlement/result").unwrap_or(entry);
        row["value"]["start"].as_array().into_iter().flatten()
    })
}

/// The asks of the hand-out in one saved run (`dispatch` and `journal`);
/// `finals` is the value the run returned, when it returned one.
pub fn dispatches(run: &str, saved: &Value, finals: Option<&Value>, ended: bool) -> Vec<Dispatch> {
    let mut out = Vec::new();
    for (key, d) in saved["dispatch"].as_object().into_iter().flatten() {
        let item = &d["hand_out_item"];
        let (Some(topic), Some(id), Some(model), Some(at_ms)) =
            (item[0].as_str(), item[1].as_str(), d["model"].as_str(), d["dispatched_at"].as_u64())
        else {
            continue;
        };
        let journal = saved["journal"].get(key);
        let said = said(journal, ended);
        let answered = matches!(said, Said::Done | Said::NotDone | Said::Failed);
        out.push(Dispatch {
            run: run.into(),
            topic: topic.into(),
            item: id.into(),
            model: model.into(),
            actual_model: d["actual_model"].as_str().map(str::to_owned),
            at_ms,
            answered_ms: d["last_activity_at"].as_u64().filter(|_| answered),
            // The cost reader knows chats by the id of their harness.
            session: d["native_session_id"].as_str().or(d["session_ref"].as_str()).map(str::to_owned),
            said,
            end: end_of(finals, ended, id),
            work: work_receipt(saved, d, key, journal),
        });
    }
    for entry in finals.and_then(Value::as_array).into_iter().flatten() {
        let (Some(id), Some(session_ref)) = (entry["id"].as_str(), entry["dotSession"].as_str()) else { continue };
        let mut starts = starts_of(saved).filter_map(|start| {
            let prompt = start["prompt"].as_str()?;
            let (topic, item) = crate::workflows::archive_policy::item(prompt)?;
            (item == id).then_some((topic, prompt))
        });
        let Some((topic, prompt)) = starts.next() else { continue };
        if starts.any(|(other, _)| other != topic) { continue; }
        out.push(Dispatch {
            run: run.into(), topic: topic.into(), item: id.into(), model: String::new(), actual_model: None,
            at_ms: 0, answered_ms: None, session: None, said: Said::Done, end: end_of(finals, ended, id),
            work: Some(WorkReceipt {
                session_ref: session_ref.into(), role: crate::workflows::archive_policy::work_role(prompt),
                pr: entry["pr"].as_str().map(str::to_owned),
            }),
        });
    }
    out
}

fn work_receipt(saved: &Value, dispatch: &Value, key: &str, journal: Option<&Value>) -> Option<WorkReceipt> {
    let answer = journal.map(|row| row.pointer("/settlement/result").unwrap_or(row));
    let ok = answer.filter(|row| row["ok"] == true);
    let turn = dispatch["turn_id"].as_str().is_some_and(|id| !id.is_empty());
    if !turn && ok.is_none() {
        return None;
    }
    let session_ref = dispatch["session_ref"].as_str().filter(|id| !id.is_empty())?.to_owned();
    let pending_role = || saved["pending"].as_array().into_iter().flatten()
        .find(|row| row["key"] == key && row["kind"] == "agent.ask")
        .and_then(|row| crate::workflows::archive_policy::work_role(row["args"]["prompt"].as_str()?));
    let from_start = || starts_of(saved).find_map(|start| {
        let prompt = start["prompt"].as_str()?;
        let (topic, id) = crate::workflows::archive_policy::item(prompt)?;
        (dispatch["hand_out_item"][0] == topic && dispatch["hand_out_item"][1] == id)
            .then(|| crate::workflows::archive_policy::work_role(prompt)).flatten()
    });
    let role = serde_json::from_value(dispatch["hand_out_role"].clone()).ok()
        .or_else(pending_role).or_else(from_start);
    let pr = ok.and_then(|row| row["value"]["pr"].as_str()).map(str::to_owned);
    Some(WorkReceipt { session_ref, role, pr })
}

fn answering_model(ask: &Dispatch) -> &str {
    ask.actual_model.as_deref().unwrap_or(&ask.model)
}

/// A cut ask ends its try; so does the end of a run that saved how the item ended there.
fn ends_try(last: &Dispatch, next: &Dispatch) -> bool {
    last.said == Said::Cut || (last.run != next.run && last.end != End::Unknown)
}

fn size_at(sizes: &[&Sized], at: u64) -> Option<Size> {
    sizes.iter().rev().find(|s| s.at_ms <= at).or(sizes.first()).map(|s| s.size)
}

/// Events and runs to rows: the asks of an item in order, cut into tries
/// wherever the model or the size changes or an ask was cut. The try that
/// holds the last ask of an item in a run counts by how the item ended in
/// that run; an earlier try followed by another in the same run was given on.
pub fn attempts(asks: &[Dispatch], sizes: &[Sized]) -> Vec<Row> {
    let mut items = BTreeMap::<(&str, &str), Vec<&Dispatch>>::new();
    for d in asks {
        items.entry((d.topic.as_str(), d.item.as_str())).or_default().push(d);
    }
    let mut known = BTreeMap::<(&str, &str), Vec<&Sized>>::new();
    for s in sizes {
        known.entry((s.topic.as_str(), s.item.as_str())).or_default().push(s);
    }
    for list in known.values_mut() {
        list.sort_by_key(|s| s.at_ms);
    }
    let mut rows = Vec::new();
    for (key, mut list) in items {
        let Some(sizes) = known.get(&key) else { continue };
        list.sort_by(|a, b| (a.at_ms, &a.run).cmp(&(b.at_ms, &b.run)));
        let mut tries: Vec<(Size, Vec<&Dispatch>)> = Vec::new();
        for d in list {
            let Some(size) = size_at(sizes, d.at_ms) else { continue };
            match tries.last_mut() {
                Some((s, asks)) if *s == size && answering_model(asks[0]) == answering_model(d) && !ends_try(asks.last().unwrap(), d) => asks.push(d),
                _ => tries.push((size, vec![d])),
            }
        }
        let count = tries.len();
        let later_in_run: Vec<bool> = (0..count)
            .map(|n| {
                let run = &tries[n].1.last().unwrap().run;
                tries[n + 1..].iter().any(|(_, asks)| asks.iter().any(|d| &d.run == run))
            })
            .collect();
        for (n, (size, asks)) in tries.into_iter().enumerate() {
            let last = asks.last().unwrap();
            let done = if asks.len() == 1 { Outcome::First } else { Outcome::Repaired };
            let not_done = if n + 1 < count { Outcome::GivenOn } else { Outcome::NotDone };
            let outcome = match (last.said, last.end) {
                (Said::Waiting, _) => continue,
                (Said::Cut, _) => Outcome::Cut,
                _ if later_in_run[n] => Outcome::GivenOn,
                (_, End::Pending) => continue,
                (_, End::Cut) => Outcome::Cut,
                (_, End::Done) => done,
                (_, End::NotDone) => not_done,
                (Said::Done, End::Unknown) => done,
                (Said::NotDone | Said::Failed, End::Unknown) => not_done,
            };
            let sessions: BTreeSet<_> = asks.iter().filter_map(|d| d.session.clone()).collect();
            rows.push(Row {
                model: answering_model(asks[0]).to_owned(),
                size,
                outcome,
                minutes: last.answered_ms.map(|end| end.saturating_sub(asks[0].at_ms) as f64 / 60_000.),
                sessions: sessions.into_iter().collect(),
                started_ms: asks[0].at_ms,
                has_all_sessions: asks.iter().all(|ask| ask.session.is_some()),
            });
        }
    }
    rows
}

/// The price of each chat at API prices, from the report of «Сколько стоили дела».
/// A chat with a model without a price has no price.
pub fn session_costs(report: &Value) -> BTreeMap<String, f64> {
    let mut costs = BTreeMap::new();
    let mut unpriced = BTreeSet::new();
    for job in report["jobs"].as_array().into_iter().flatten() {
        for branch in job["branches"].as_array().into_iter().flatten() {
            let Some(session) = branch["session"].as_str() else { continue };
            for amount in branch["models"].as_object().into_iter().flat_map(|m| m.values()) {
                if amount["unpriced"] == true {
                    unpriced.insert(session.to_owned());
                }
                *costs.entry(session.to_owned()).or_insert(0.) += amount["apiUsd"].as_f64().unwrap_or_default();
            }
        }
    }
    costs.retain(|session, _| !unpriced.contains(session));
    costs
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Percent {
    pub first: u32,
    pub repaired: u32,
    pub given_on: u32,
    pub not_done: u32,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Cell {
    pub model: String,
    pub size: Size,
    pub given: u32,
    pub first: u32,
    pub repaired: u32,
    pub given_on: u32,
    pub not_done: u32,
    pub cut: u32,
    /// Shares of the tries that were not cut, from 20 of them on.
    pub percent: Option<Percent>,
    pub minutes: Option<f64>,
    pub usd: Option<f64>,
    /// Fewer than 5 tries that were not cut: the page greys the numbers.
    pub sparse: bool,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Table {
    pub cells: Vec<Cell>,
}

pub const SPARSE_BELOW: u32 = 5;
pub const PERCENT_FROM: u32 = 20;

/// Solved at the first try, and not solved so, per model and size; a cut try says nothing.
pub fn tried(rows: &[Row]) -> BTreeMap<(String, Size), (u32, u32)> {
    let mut found = BTreeMap::new();
    for row in rows.iter().filter(|row| row.outcome != Outcome::Cut) {
        let (solved, failed): &mut (u32, u32) = found.entry((row.model.clone(), row.size)).or_default();
        *if row.outcome == Outcome::First { solved } else { failed } += 1;
    }
    found
}

/// Median API cost of successfully finished size M items, from the same
/// observations as the model results table. An attempt must fit inside the
/// usage report's time window and every chat needs a known cost.
pub(super) fn finished_medium_costs(
    rows: &[Row],
    from_ms: u64,
    prices: &Value,
    cost: impl Fn(&str, &str) -> Option<f64>,
) -> BTreeMap<String, f64> {
    let mut by_model = BTreeMap::<_, Vec<_>>::new();
    for row in rows.iter().filter(|r| r.size == Size::M && matches!(r.outcome, Outcome::First | Outcome::Repaired)) {
        if row.started_ms < from_ms || !row.has_all_sessions || row.sessions.is_empty() {
            continue;
        }
        let Some(usd) = row.sessions.iter().map(|session| cost(session, &row.model)).sum::<Option<f64>>() else { continue };
        if !usd.is_finite() || usd <= 0. {
            continue;
        }
        // Use the same versioned model ID as the measured token rates.
        if let Some(id) = crate::adapters::worker_usage::model_id(prices, &row.model) {
            by_model.entry(id.to_owned()).or_default().push(usd);
        }
    }
    by_model.into_iter()
        .filter(|(_, prices)| prices.len() >= 5)
        .filter_map(|(model, prices)| Some((model, median(prices)?)))
        .collect()
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    (n > 0).then(|| (values[(n - 1) / 2] + values[n / 2]) / 2.)
}

fn share(part: u32, of: u32) -> u32 {
    (100. * part as f64 / of as f64).round() as u32
}

/// Rows to the table: one cell per model and size, by model and then S, M, L.
#[cfg(test)]
pub fn table(rows: &[Row], costs: &BTreeMap<String, f64>) -> Table {
    table_with_costs(rows, |session, _| costs.get(session).copied())
}

pub(super) fn table_with_costs(rows: &[Row], cost: impl Fn(&str, &str) -> Option<f64>) -> Table {
    let mut groups = BTreeMap::<(&str, Size), Vec<&Row>>::new();
    for row in rows {
        groups.entry((row.model.as_str(), row.size)).or_default().push(row);
    }
    let cells = groups
        .into_iter()
        .map(|((model, size), rows)| {
            let count = |o: Outcome| rows.iter().filter(|r| r.outcome == o).count() as u32;
            let counted: Vec<_> = rows.iter().filter(|r| r.outcome != Outcome::Cut).collect();
            let n = counted.len() as u32;
            let (first, repaired, given_on, not_done) =
                (count(Outcome::First), count(Outcome::Repaired), count(Outcome::GivenOn), count(Outcome::NotDone));
            let usd = counted.iter().filter_map(|r| {
                (!r.sessions.is_empty())
                    .then(|| r.sessions.iter().map(|s| cost(s, model)).sum::<Option<f64>>())
                    .flatten()
            });
            Cell {
                model: model.to_owned(),
                size,
                given: rows.len() as u32,
                first,
                repaired,
                given_on,
                not_done,
                cut: count(Outcome::Cut),
                percent: (n >= PERCENT_FROM).then(|| Percent {
                    first: share(first, n),
                    repaired: share(repaired, n),
                    given_on: share(given_on, n),
                    not_done: share(not_done, n),
                }),
                minutes: median(counted.iter().filter_map(|r| r.minutes).collect()),
                usd: median(usd.collect()),
                sparse: n < SPARSE_BELOW,
            }
        })
        .collect();
    Table { cells }
}
