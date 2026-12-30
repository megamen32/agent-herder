//! Which shared items wait for others, and which of them to start first.
//! `after` is the only thing people state; the order and the parallel work
//! follow from it, so there is no separate plan to keep in step.

use super::deferred::{Standing, standing};
use super::goal::GoalState;
use super::model::Channel;
use super::task::{Task, member_for, start_of, task_key};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use work_graph::Link;

/// How hard an item is for whoever does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Size {
    #[serde(alias = "s")]
    S,
    #[serde(alias = "m")]
    M,
    #[serde(alias = "l")]
    L,
}

/// What it is good for, the best first. An item without it stands in the middle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gain {
    /// The owner notices the result.
    Owner,
    /// Herder keeps working: speed, faults nobody has met yet.
    #[default]
    Upkeep,
    /// Only the code looks better: splits, renames, tests and texts about what already works.
    Tidy,
}

fn weight(task: &Task) -> u32 {
    match task.size {
        Some(Size::S) => 1,
        Some(Size::M) | None => 2,
        Some(Size::L) => 4,
    }
}

fn open<'a>(channel: &'a Channel, id: &str) -> Option<&'a Task> {
    channel.tasks.get(&task_key(id)).filter(|task| task.goal.state.open())
}

/// Whether `from` waits, directly or through others, for the item `key`.
fn waits_for(channel: &Channel, from: &str, key: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut next = vec![task_key(from)];
    while let Some(id) = next.pop() {
        if id == key {
            return true;
        }
        if seen.insert(id.clone())
            && let Some(task) = open(channel, &id)
        {
            next.extend(task.after.iter().map(|id| task_key(id)));
        }
    }
    false
}

/// The open items that `task` waits for. An unknown id and a circle hold
/// nothing: a mistake in the plan must not stop the work.
pub fn unmet<'a>(channel: &'a Channel, task: &Task) -> Vec<&'a Task> {
    let links: Vec<Link> = channel.tasks.values().map(|candidate| Link {
        id: task_key(&candidate.id),
        parent: None,
        after: candidate.after.iter().map(|id| task_key(id)).collect(),
        closed: !candidate.goal.state.open(),
    }).collect();
    let unmet = work_graph::unmet(&links, &task_key(&task.id));
    unmet.into_iter().filter_map(|link| channel.tasks.get(&task_key(&link.id))).collect()
}

/// Whether an open item waits for this one.
pub fn waited_for(channel: &Channel, id: &str) -> bool {
    let waits = |task: &Task| unmet(channel, task).iter().any(|before| task_key(&before.id) == task_key(id));
    channel.tasks.values().any(|task| task.goal.state.open() && waits(task))
}

/// The items before `task` that no longer hold it.
pub fn closed_before<'a>(channel: &'a Channel, task: &'a Task) -> impl Iterator<Item = &'a Task> {
    let known = task.after.iter().filter_map(|id| channel.tasks.get(&task_key(id)));
    known.filter(|before| !before.goal.state.open())
}

/// What is wrong with the `after` of an item, for whoever wrote it.
pub fn plan_hint(channel: &Channel, task: &Task) -> Option<String> {
    let key = task_key(&task.id);
    let named = |wrong: &dyn Fn(&str) -> bool| -> Vec<&str> {
        task.after.iter().map(String::as_str).filter(|id| wrong(id)).collect()
    };
    let unknown = named(&|id| !channel.tasks.contains_key(&task_key(id)));
    let circle = named(&|id| open(channel, id).is_some() && waits_for(channel, id, &key));
    let told = |ids: Vec<&str>, why: &str| (!ids.is_empty()).then(|| format!("{}: {why}.", ids.join(", ")));
    let parts = [
        told(unknown, "no such item yet, so nothing waits for it"),
        told(circle, "waits for this item itself, so neither waits"),
    ];
    let text = parts.into_iter().flatten().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// The weight of the longest chain that starts with each open item: the item
/// with the longest one decides when everything is ready.
pub fn chains(channel: &Channel) -> BTreeMap<String, u32> {
    let tasks: Vec<&Task> = channel.tasks.values().filter(|task| task.goal.state.open()).collect();
    let mut chains: BTreeMap<String, u32> =
        tasks.iter().map(|task| (task_key(&task.id), weight(task))).collect();
    let edges: Vec<(String, String, u32)> = tasks
        .iter()
        .flat_map(|task| {
            let befores = unmet(channel, task).into_iter();
            befores.map(|before| (task_key(&before.id), task_key(&task.id), weight(before)))
        })
        .collect();
    // `unmet` leaves out circles, so this settles after the longest chain.
    loop {
        let mut changed = false;
        for (before, after, own) in &edges {
            let through = own + chains[after];
            if chains[before] < through {
                chains.insert(before.clone(), through);
                changed = true;
            }
        }
        if !changed {
            return chains;
        }
    }
}

/// The best gain each open item leads to: its own or that of an item waiting for it.
pub fn gains(channel: &Channel) -> BTreeMap<String, Gain> {
    let mut gains = BTreeMap::new();
    // The best first, so every item is settled the first time it is met.
    let mut groups = BTreeMap::<Gain, Vec<&Task>>::new();
    for task in channel.tasks.values().filter(|task| task.goal.state.open()) {
        groups.entry(super::tree::gain(channel, task)).or_default().push(task);
    }
    for (gain, mut next) in groups {
        while let Some(task) = next.pop() {
            let key = task_key(&task.id);
            if !gains.contains_key(&key) {
                gains.insert(key, gain);
                next.extend(task.after.iter().filter_map(|id| open(channel, id)));
            }
        }
    }
    gains
}

/// The items that may start once `closed` is closed.
pub fn released<'a>(channel: &'a Channel, closed: &str, now_ms: i64) -> Vec<&'a Task> {
    let key = task_key(closed);
    let last = |task: &Task| {
        let unmet = unmet(channel, task);
        !unmet.is_empty() && unmet.iter().all(|before| task_key(&before.id) == key)
    };
    channel
        .tasks
        .values()
        .filter(|task| task.goal.state == GoalState::Open)
        .filter(|task| standing(channel, task, now_ms) == Standing::After && last(task))
        .collect()
}

/// Who hears that an item may start.
pub fn starter(channel: &Channel, task: &Task) -> Option<String> {
    task.assignee.clone().or_else(|| member_for(channel, task.area.as_deref()))
}

/// What the items before `task` left, so that nobody has to look it up.
pub fn results(channel: &Channel, task: &Task, closed: &Task) -> String {
    let left = |id: &String| {
        let known = channel.tasks.get(&task_key(id));
        let before = if task_key(id) == task_key(&closed.id) { Some(closed) } else { known };
        let before = before?;
        let note = before.goal.note.as_deref()?;
        Some(format!("\n{} ({}): {note}", before.id, word(before.goal.state)))
    };
    let text: String = task.after.iter().filter_map(left).collect();
    if text.is_empty() { text } else { format!("\nBefore it:{}", start_of(&text)) }
}

fn word(state: GoalState) -> &'static str {
    match state {
        GoalState::Done => "done",
        GoalState::Cancelled => "cancelled",
        _ => "open",
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
