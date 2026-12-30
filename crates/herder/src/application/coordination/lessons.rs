//! Lessons of earlier items. One half of the fitting items of the hand-out
//! gets a lesson and the other half does not, so that the difference shows
//! whether it helps. A lesson is a record of kind `lesson` in the memory of a
//! project, or in `common/` for all projects; removing the record retires it.

use super::channel::{Channel, GoalState, Task, TaskLine, Trial};
use super::memory_record::{Memory, MemoryKind};
use super::hand_out::is_hands;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// The public topic and stable key prefix of the lessons in `common/`.
pub const COMMON: &str = "lessons";
/// More advice than this is not read.
const MAX_LESSONS: usize = 5;
/// Too few finished items in a half say nothing.
const MIN_ITEMS: usize = 30;
/// From here on a difference worth having would have shown.
const ENOUGH_ITEMS: usize = 400;
/// Stricter than the usual 1.96, because people look at the numbers every day.
const SURE: f64 = 2.6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lesson {
    /// `topic/id`.
    pub key: String,
    pub text: String,
    /// What it was learned from.
    pub source: Option<String>,
}

pub(super) fn memory_project(topic: &str) -> &str {
    if topic == COMMON { "common" } else { topic }
}

fn lessons(topic: &str, records: &[Memory]) -> Vec<Lesson> {
    let topic = if topic == "common" { COMMON } else { topic };
    records.iter().filter(|memory| memory.kind == MemoryKind::Lesson)
        .map(|memory| Lesson { key: format!("{topic}/{}", memory.id), text: memory.text.clone(), source: memory.source.clone() })
        .collect()
}

/// The lessons of a project with the common ones, without duplicates.
pub(super) fn fitting(topic: &str, own: Vec<Lesson>, common: &[Lesson]) -> Vec<Lesson> {
    if memory_project(topic) == "common" {
        return common.to_vec();
    }
    own.into_iter().chain(common.iter().cloned()).collect()
}

/// The same item and lesson always fall into the same half.
fn draw(topic: &str, id: &str, lesson: &str) -> [u8; 32] {
    Sha256::digest(format!("{topic}\0{}\0{lesson}", id.trim().to_lowercase())).into()
}

/// The lessons an item is given and those kept from it. A started item keeps
/// what it started with.
fn halves(topic: &str, task: &Task, fitting: &[Lesson]) -> (Vec<String>, Vec<String>) {
    if let Some(trial) = &task.trial {
        return (trial.with.clone(), trial.without.clone());
    }
    let mut drawn: Vec<_> = fitting.iter().map(|lesson| (draw(topic, &task.id, &lesson.key), &lesson.key)).collect();
    drawn.sort();
    drawn.truncate(MAX_LESSONS);
    let (with, without): (Vec<_>, Vec<_>) = drawn.into_iter().partition(|(hash, _)| hash[31] & 1 == 0);
    let keys = |half: Vec<([u8; 32], &String)>| half.into_iter().map(|(_, key)| key.clone()).collect();
    (keys(with), keys(without))
}

/// The lines for the worker's prompt; empty without lessons.
pub fn advice(topic: &str, task: &Task, fitting: &[Lesson]) -> String {
    let (with, _) = halves(topic, task, fitting);
    let texts = with.iter().filter_map(|key| fitting.iter().find(|lesson| lesson.key == *key));
    texts.map(|lesson| format!("\n- {}", lesson.text)).collect()
}

/// A worker takes the item. None when there is nothing to compare.
pub fn begin(topic: &str, task: &Task, fitting: &[Lesson], now_ms: i64) -> Option<Trial> {
    if let Some(trial) = &task.trial {
        // Opened again after an end: the end did not hold.
        let again = trial.again + u32::from(trial.finished.is_some());
        return Some(Trial { again, started_ms: Some(now_ms), finished: None, ..trial.clone() });
    }
    let (with, without) = halves(topic, task, fitting);
    let any = !with.is_empty() || !without.is_empty();
    any.then(|| Trial { with, without, started_ms: Some(now_ms), ..Trial::default() })
}

/// A worker that takes an item writes down which lessons it was given.
pub fn taken(channel: &Channel, topic: &str, line: TaskLine, fitting: &[Lesson], now_ms: i64) -> TaskLine {
    let takes = line.goal.state == Some(GoalState::Active) && is_hands(&line.goal.from);
    let task = channel.tasks.get(&line.id.trim().to_lowercase()).filter(|task| takes && task.assignee.as_ref() != Some(&line.goal.from));
    let trial = task.and_then(|task| begin(topic, task, fitting, now_ms));
    TaskLine { trial, ..line }
}

/// How a try ended for the item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Try {
    Done,
    /// Stronger models go on.
    Raised,
    GaveUp,
    /// No answer: says nothing about the work.
    Lost,
}

/// A worker answered, after being asked `again` times to go on or to repair.
pub fn end(trial: &Trial, ended: Try, again: u32, now_ms: i64) -> Trial {
    let worked = trial.started_ms.filter(|_| ended != Try::Lost).map_or(0, |start| (now_ms - start).max(0));
    Trial {
        again: trial.again + again + u32::from(ended == Try::Raised),
        worked_ms: trial.worked_ms + worked,
        started_ms: None,
        finished: match ended {
            Try::Done => Some(true),
            Try::GaveUp => Some(false),
            Try::Raised | Try::Lost => None,
        },
        ..trial.clone()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Half {
    /// Finished items.
    pub items: usize,
    /// Of them: asked again, or never done.
    pub trouble: usize,
    /// Median time in work.
    pub minutes: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Early,
    Helps,
    Harms,
    NoDifference,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Compared {
    pub key: String,
    /// None when the lesson is retired.
    pub text: Option<String>,
    pub source: Option<String>,
    pub with: Half,
    pub without: Half,
    pub verdict: Verdict,
}

fn half(trials: &[&Trial]) -> Half {
    let mut times: Vec<i64> = trials.iter().map(|trial| trial.worked_ms).collect();
    times.sort_unstable();
    let trouble = |trial: &&&Trial| trial.again > 0 || trial.finished == Some(false);
    Half {
        items: trials.len(),
        trouble: trials.iter().filter(trouble).count(),
        minutes: times.get(times.len() / 2).map_or(0, |ms| ms / 60_000),
    }
}

/// Compares the shares of items with trouble.
fn verdict(with: Half, without: Half) -> Verdict {
    let least = with.items.min(without.items);
    if least < MIN_ITEMS {
        return Verdict::Early;
    }
    let (a, b) = (with.items as f64, without.items as f64);
    let all = (with.trouble + without.trouble) as f64 / (a + b);
    let spread = (all * (1.0 - all) * (1.0 / a + 1.0 / b)).sqrt();
    let better = without.trouble as f64 / b - with.trouble as f64 / a;
    match (spread > 0.0).then(|| better / spread) {
        Some(sure) if sure >= SURE => Verdict::Helps,
        Some(sure) if sure <= -SURE => Verdict::Harms,
        _ if least >= ENOUGH_ITEMS => Verdict::NoDifference,
        _ => Verdict::Early,
    }
}

/// Every lesson that is given or was tried, with its two halves.
pub fn compare<'a>(lessons: &[Lesson], trials: impl IntoIterator<Item = &'a Trial>) -> Vec<Compared> {
    let mut halves: BTreeMap<&str, [Vec<&Trial>; 2]> =
        lessons.iter().map(|lesson| (lesson.key.as_str(), Default::default())).collect();
    for trial in trials.into_iter().filter(|trial| trial.finished.is_some()) {
        for (side, keys) in [&trial.with, &trial.without].into_iter().enumerate() {
            for key in keys {
                halves.entry(key).or_default()[side].push(trial);
            }
        }
    }
    let row = |(key, [with, without]): (&str, [Vec<&Trial>; 2])| {
        let lesson = lessons.iter().find(|lesson| lesson.key == key);
        let (with, without) = (half(&with), half(&without));
        Compared {
            key: key.into(),
            text: lesson.map(|lesson| lesson.text.clone()),
            source: lesson.and_then(|lesson| lesson.source.clone()),
            with,
            without,
            verdict: verdict(with, without),
        }
    };
    halves.into_iter().map(row).collect()
}

/// Read the shared files at the I/O boundary. Missing memory never stops hand-out.
#[cfg(unix)]
pub(super) fn read(topic: &str) -> Vec<Lesson> {
    lessons(topic, &super::memory_files::records(topic))
}

/// The comparison over all projects for the owner's page.
#[cfg(unix)]
pub fn comparison(store: &super::channel_store::ChannelStore) -> std::io::Result<Vec<Compared>> {
    let mut known = Vec::new();
    if let Ok(root) = super::memory_files::root()
        && let Ok(entries) = std::fs::read_dir(root)
    {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && let Ok(project) = entry.file_name().into_string()
                && project != COMMON
            {
                known.extend(read(&project));
            }
        }
    }
    let mut trials = Vec::new();
    for topic in store.topics()? {
        let Some(channel) = store.topic_path(&topic).and_then(|path| store.read(&path).ok()) else { continue };
        trials.extend(channel.tasks.into_values().filter_map(|task| task.trial));
    }
    Ok(compare(&known, &trials))
}

#[cfg(test)]
#[path = "lessons_tests.rs"]
mod tests;
