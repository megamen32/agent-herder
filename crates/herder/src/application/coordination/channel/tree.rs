//! The goal tree: shared items with a `parent` form a tree of any depth, a
//! goal at the top, directions under it, work under those. Nothing here is
//! stored; what a branch needs follows from its items and the clock. An
//! unknown parent or a circle holds nothing: a mistake in the plan must not
//! stop the work.

use super::deferred::{look_at, parse_due, waits_for_time};
use super::goal::GoalState;
use super::model::Channel;
use super::plan::Gain;
use super::task::{Task, task_key};
use std::collections::BTreeSet;

/// Nothing below a branch changed for so long: somebody has to look at it.
pub const QUIET_MS: i64 = 24 * 60 * 60 * 1000;
/// How many open directions a hint names.
const MAX_NAMED: usize = 8;
/// How much of a first line a path or a hint repeats.
const SHORT_CHARS: usize = 80;

pub const NOTHING_UNDER: &str = "nothing under it yet";
pub const ALL_CLOSED: &str = "all under it closed";
pub const ALL_PUT_OFF: &str = "only put-off items under it";
pub const ALL_STUCK: &str = "everything under it stuck";
pub const QUIET: &str = "nothing below changed for a day";
pub const OWNER_SAID: &str = "the owner said their word";
pub const CONDITION: &str = "its condition is due for a look";

/// What an open branch needs now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// Something under it is being done, can start, or waits for its time.
    Moving,
    Decide { reason: &'static str },
    /// It has a question for the owner.
    Owner,
    /// Put off with `due`.
    Later,
    Closed,
}

impl Need {
    pub fn word(self) -> &'static str {
        match self {
            Need::Moving => "moving",
            Need::Decide { .. } => "decide",
            Need::Owner => "owner",
            Need::Later => "later",
            Need::Closed => "closed",
        }
    }

    pub fn reason(self) -> Option<&'static str> {
        match self {
            Need::Decide { reason } => Some(reason),
            _ => None,
        }
    }
}

fn named<'a>(channel: &'a Channel, id: &str) -> Option<&'a Task> {
    channel.tasks.get(&task_key(id))
}

fn given(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|value| !value.is_empty())
}

/// Whether walking up from `start` by the written parents reaches `key`.
fn reaches(channel: &Channel, start: &Task, key: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut next = Some(start);
    while let Some(task) = next {
        let at = task_key(&task.id);
        if at == key {
            return true;
        }
        if !seen.insert(at) {
            return false;
        }
        next = given(&task.parent).and_then(|id| named(channel, id));
    }
    false
}

/// The item it serves: a known one that does not serve it back.
pub fn parent_of<'a>(channel: &'a Channel, task: &Task) -> Option<&'a Task> {
    let parent = named(channel, given(&task.parent)?)?;
    if parent.parent.is_none() { return Some(parent); }
    (!reaches(channel, parent, &task_key(&task.id))).then_some(parent)
}

/// The goal of another topic that a goal names as `parent` (`topic/id`). It
/// only places the goal in the brief view of all topics; it holds nothing.
pub fn above_topic(task: &Task) -> Option<(&str, &str)> {
    if given(&task.level) != Some("goal") {
        return None;
    }
    let (topic, id) = given(&task.parent)?.split_once('/')?;
    let fine = super::decide::validate_topic(topic).is_ok() && !id.trim().is_empty();
    fine.then_some((topic, id.trim()))
}

/// The items above it, the root first.
pub fn path<'a>(channel: &'a Channel, task: &Task) -> Vec<&'a Task> {
    let mut up = Vec::new();
    let mut next = parent_of(channel, task);
    while let Some(parent) = next {
        up.push(parent);
        next = parent_of(channel, parent);
    }
    up.reverse();
    up
}

/// Maintain the reverse links on replay, including moves and cleared parents.
pub(in crate::application::coordination) fn record(channel: &mut Channel, key: String, task: Task) {
    if let Some(old) = channel.tasks.get(&key) {
        if let Some(parent) = given(&old.parent)
            && let Some(set) = channel.children.get_mut(&task_key(parent)) {
            set.remove(&key);
        }
        if old.measure != task.measure {
            channel.unchanged.remove(&key);
        } else if task.measure.is_some() && task.goal.state == GoalState::Open
            && task.goal.note.is_some() && (old.goal.state == GoalState::Active || task.goal.note != old.goal.note) {
            *channel.unchanged.entry(key.clone()).or_default() += 1;
        }
    }
    if let Some(parent) = given(&task.parent) {
        channel.children.entry(task_key(parent)).or_default().insert(key.clone());
    }
    channel.tasks.insert(key, task);
}

/// The items right under it, open or closed.
pub fn children<'a>(channel: &'a Channel, task: &Task) -> Vec<&'a Task> {
    let key = task_key(&task.id);
    channel.children.get(&key).into_iter().flatten().filter_map(|id| channel.tasks.get(id))
        .filter(|child| parent_of(channel, child).is_some()).collect()
}

/// Everything under it, at any depth.
pub(super) fn below<'a>(channel: &'a Channel, task: &Task) -> Vec<&'a Task> {
    let mut all = Vec::new();
    let mut next = children(channel, task);
    while let Some(child) = next.pop() {
        next.extend(children(channel, child));
        all.push(child);
    }
    all
}

/// A branch is planned, never handed out as work.
pub fn branch(channel: &Channel, task: &Task) -> bool {
    given(&task.level).is_some() || channel.children.get(&task_key(&task.id)).is_some_and(|ids| {
        ids.iter().any(|id| channel.tasks.get(id).is_some_and(|child| parent_of(channel, child).is_some()))
    })
}

/// Whether an item above it was cancelled: then its open items wait with it.
pub fn cancelled(channel: &Channel, task: &Task) -> bool {
    let mut next = parent_of(channel, task);
    while let Some(parent) = next {
        if parent.goal.state == GoalState::Cancelled { return true; }
        next = parent_of(channel, parent);
    }
    false
}

/// Its own gain, else that of the nearest item above that has one.
pub fn gain(channel: &Channel, task: &Task) -> Gain {
    let mut next = Some(task);
    while let Some(item) = next {
        if let Some(gain) = item.gain { return gain; }
        next = parent_of(channel, item);
    }
    Gain::default()
}

fn ms(at: &Option<String>) -> Option<i64> {
    at.as_deref().and_then(parse_due)
}

/// Whether an open item right under a branch is stuck, and whether it is a
/// branch that needs a decision of its own.
fn stuck_or_deciding(channel: &Channel, child: &Task, now_ms: i64) -> (bool, bool) {
    if branch(channel, child) {
        let need = need(channel, child, now_ms);
        return (need == Need::Owner, matches!(need, Need::Decide { .. }));
    }
    // The same as `leaf(..)` without reading the others.
    if super::pull_wait::current(child).is_some() {
        return (false, false);
    }
    let waits = child.needs_owner || super::remind::come(child, now_ms) || child.goal.state == GoalState::Blocked;
    let look = child.goal.state == GoalState::Open && look_at(child).is_some_and(|at| at <= now_ms);
    (waits, look && !waits)
}

/// What a branch needs: see docs/goal-tree.md, "What runs by itself". A
/// decision is any change of the branch's own line after the last change below.
pub fn need(channel: &Channel, task: &Task, now_ms: i64) -> Need {
    if !task.goal.state.open() || cancelled(channel, task) {
        return Need::Closed;
    }
    if task.goal.state == GoalState::Active && task.assignee.as_deref().is_some_and(super::super::hand_out::is_hands) {
        return Need::Moving;
    }
    if task.needs_owner || super::remind::come(task, now_ms) {
        return Need::Owner;
    }
    if task.owner_said.is_some() {
        return Need::Decide { reason: OWNER_SAID };
    }
    if super::pull_wait::current(task).is_some() {
        return Need::Later;
    }
    if let Some(at) = look_at(task) {
        return if at > now_ms { Need::Later } else { Need::Decide { reason: CONDITION } };
    }
    if ms(&task.due).is_some_and(|due| due > now_ms) {
        return Need::Later;
    }
    let under = children(channel, task);
    let open: Vec<&Task> = under.iter().copied().filter(|child| child.goal.state.open()).collect();
    let last_below = below(channel, task).iter().filter_map(|child| ms(&child.goal.at)).max();
    let own = ms(&task.goal.at);
    let decided = match last_below {
        Some(below) => own.is_some_and(|own| own > below),
        None => own.zip(ms(&task.goal.since)).is_some_and(|(own, since)| own > since),
    };
    let states: Vec<(bool, bool)> = open.iter().map(|child| stuck_or_deciding(channel, child, now_ms)).collect();
    // A branch below that needs a decision gets it first.
    let deciding = states.iter().any(|(_, deciding)| *deciding);
    // Put-off work moves nothing: only put-off items under it ask for a
    // decision, unless the branch was itself decided after the last change below.
    let put_off = !open.is_empty() && open.iter().all(|child| {
        super::pull_wait::current(child).is_none() && waits_for_time(child, now_ms)
    });
    let reason = if under.is_empty() {
        Some(NOTHING_UNDER)
    } else if open.is_empty() {
        Some(ALL_CLOSED)
    } else if put_off {
        Some(ALL_PUT_OFF)
    } else if !deciding && states.iter().all(|(stuck, _)| *stuck) {
        Some(ALL_STUCK)
    } else {
        None
    };
    let quiet = own.max(last_below).is_some_and(|at| now_ms - at >= QUIET_MS);
    match reason {
        Some(reason) if !decided => Need::Decide { reason },
        _ if quiet && !deciding => Need::Decide { reason: QUIET },
        _ => Need::Moving,
    }
}

/// How the items right under a branch stand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Counts {
    pub open: usize,
    pub active: usize,
    pub stuck: usize,
    pub done: usize,
}

pub fn counts(channel: &Channel, task: &Task) -> Counts {
    let mut counts = Counts::default();
    for child in children(channel, task) {
        match child.goal.state {
            _ if child.needs_owner && child.goal.state.open() => counts.stuck += 1,
            GoalState::Blocked if super::pull_wait::current(child).is_some() => counts.open += 1,
            GoalState::Blocked => counts.stuck += 1,
            GoalState::Open => counts.open += 1,
            GoalState::Active => counts.active += 1,
            GoalState::Done => counts.done += 1,
            GoalState::Cancelled => {}
        }
    }
    counts
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(SHORT_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.into(),
    }
}

/// One line for the worker: what its item is for, level by level.
pub fn purpose(channel: &Channel, task: &Task) -> Option<String> {
    let up = path(channel, task);
    (!up.is_empty()).then(|| {
        let names: Vec<String> = up.iter().map(|above| first_line(&above.goal.text)).collect();
        format!("What it is for: {}", names.join(" > "))
    })
}

/// What is wrong with the place of an item in the tree, for whoever wrote it.
pub fn hint(channel: &Channel, task: &Task) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(id) = given(&task.parent) {
        match named(channel, id) {
            None if above_topic(task).is_some() => {}
            None => parts.push(format!("parent {id}: no such item in this topic, so it serves nothing yet.")),
            Some(_) if parent_of(channel, task).is_none() => {
                parts.push(format!("parent {id}: it is under this item itself, a circle, so neither serves the other."))
            }
            Some(_) => {}
        }
    }
    if !task.goal.state.open() {
        let open: Vec<String> = below(channel, task).iter().filter(|child| child.goal.state.open()).map(|child| child.id.clone()).collect();
        if !open.is_empty() {
            parts.push(format!("Closed with open items under it: {}. Close or move them.", open.join(", ")));
        }
    }
    if given(&task.parent).is_none() && given(&task.level).is_none() && task.goal.state.open() {
        parts.extend(unplaced(channel, task));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// An item that serves no direction, in a topic that has a goal.
fn unplaced(channel: &Channel, task: &Task) -> Option<String> {
    let live = |other: &&Task| other.goal.state.open() && !cancelled(channel, other);
    let has_goal = channel.tasks.values().filter(live).any(|other| given(&other.level) == Some("goal"));
    if !has_goal || branch(channel, task) {
        return None;
    }
    let directions: Vec<String> = channel
        .tasks
        .values()
        .filter(live)
        .filter(|other| given(&other.level) == Some("direction"))
        .take(MAX_NAMED)
        .map(|other| format!("{} ({})", other.id, first_line(&other.goal.text)))
        .collect();
    let named = if directions.is_empty() { "none open yet".to_owned() } else { directions.join("; ") };
    Some(format!("This topic has a goal; set parent to the direction this item serves. Open directions: {named}."))
}

fn live(channel: &Channel, task: &Task) -> bool {
    task.goal.state.open() && !cancelled(channel, task)
}

/// What an agent new to a topic with a goal is told, in two lines: the goal,
/// and the direction its own items serve, or the open directions when none.
pub fn orientation(channel: &Channel, me: &str) -> Option<String> {
    let level = |task: &Task, word: &str| given(&task.level) == Some(word);
    let mine: Vec<&Task> = channel.tasks.values().filter(|task| live(channel, task) && task.assignee.as_deref() == Some(me)).collect();
    let served = |word: &str| {
        mine.iter().find_map(|task| path(channel, task).into_iter().chain([*task]).rev().find(|above| level(*above, word)))
    };
    let goal = served("goal").or_else(|| channel.tasks.values().find(|task| live(channel, task) && level(*task, "goal")))?;
    let first = format!("Goal of this topic: {}: {}", goal.id, first_line(&goal.goal.text));
    let second = match served("direction") {
        Some(direction) => format!("Your items serve {}: {}", direction.id, first_line(&direction.goal.text)),
        None => {
            let open: Vec<&str> = channel.tasks.values()
                .filter(|task| live(channel, task) && level(*task, "direction"))
                .take(MAX_NAMED).map(|task| task.id.as_str()).collect();
            if open.is_empty() {
                "No open directions yet; file items under the goal.".to_owned()
            } else {
                format!("Open directions: {}. File your items with parent set to the one they serve.", open.join(", "))
            }
        }
    };
    Some(format!("{first}\n{second}"))
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
