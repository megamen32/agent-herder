//! Work that was put off: when an item is due, who is asked first, when it is
//! free for anyone, and which free items a newcomer gets. Nothing here is
//! stored: an item's standing follows from its lines and the clock, so a dead
//! author or a dead holder cannot keep it.

use super::decide::{PostInput, decide_post};
use super::follow;
use super::gather::{About, marked};
use super::goal::GoalState;
use super::model::{Channel, Kind};
use super::plan::{chains, closed_before, gains, unmet};
use super::tag::Tag;
use super::task::{Clock, Task, member_for, start_of, task_key};
use chrono::{DateTime, NaiveDate};
use serde::Serialize;

/// How long the asked member has to answer before the item is free.
pub const ANSWER_MS: i64 = 60 * 60 * 1000;
/// A taken item that nobody touched for so long is free again.
pub const HOLD_MS: i64 = 24 * 60 * 60 * 1000;
/// A condition in words without a date is looked at again so long after the
/// last change of its item.
pub const LOOK_AGAIN_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Who writes the letters about due items.
pub(super) const HERDER: &str = "herder";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Branch,
    Decide,
    /// Put off to a later time.
    Later,
    /// Progress depends on checks, merge or rollout of a named PR.
    Pull,
    /// Other items have to be closed first.
    After,
    /// Offered to `assignee`, who still has time to answer.
    Asked,
    /// Anyone may take it.
    Free,
    Held,
    /// Blocked, or for the owner to decide.
    Waits,
    Closed,
}

/// A moment, or the start of a day in UTC.
pub fn parse_due(due: &str) -> Option<i64> {
    let due = due.trim();
    let moment = DateTime::parse_from_rfc3339(due).map(|at| at.timestamp_millis());
    moment.ok().or_else(|| {
        let day = NaiveDate::parse_from_str(due, "%Y-%m-%d").ok()?;
        Some(day.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis())
    })
}

fn due_ms(task: &Task) -> Option<i64> {
    task.due.as_deref().and_then(parse_due)
}

fn changed_ms(task: &Task) -> Option<i64> {
    task.goal.at.as_deref().and_then(parse_due)
}

/// When the planner looks again at an item put off `until` a condition: on
/// its date when that was set after its last change, else a week after that
/// change. `None`: it has no condition.
pub fn look_at(task: &Task) -> Option<i64> {
    task.until.as_deref().map(str::trim).filter(|until| !until.is_empty())?;
    let changed = changed_ms(task).unwrap_or_default();
    Some(due_ms(task).filter(|due| *due > changed).unwrap_or(changed + LOOK_AGAIN_MS))
}

/// Put off, by a date or a condition, and its time has not come.
pub fn waits_for_time(task: &Task, now_ms: i64) -> bool {
    look_at(task).map_or_else(|| due_ms(task).is_some_and(|due| due > now_ms), |at| at > now_ms)
}

/// How long nobody changed it; a time that cannot be read takes the item from
/// nobody.
pub fn quiet_for(task: &Task, now_ms: i64) -> i64 {
    changed_ms(task).map_or(0, |at| now_ms - at)
}

/// The deferrer is the writer of the condition or date, not the assignee.
pub(super) fn author(current: Option<&Task>, line: &super::TaskLine, due: Option<&str>, until: Option<&str>) -> Option<String> {
    let set = |s: Option<&str>| s.is_some_and(|s| !s.trim().is_empty());
    if !set(due) && !set(until) {
        return None;
    }
    if set(line.due.as_deref()) || set(line.until.as_deref()) || line.remind == Some(true) {
        let who = &line.goal.from;
        return Some(if line.remind == Some(true) || who == "owner" {
            "owner".into()
        } else if super::super::hand_out::is_hands(who) {
            HERDER.into()
        } else {
            who.clone()
        });
    }
    current.and_then(|task| task.deferred_by.clone())
}

pub fn standing(channel: &Channel, task: &Task, now_ms: i64) -> Standing {
    if !task.goal.state.open() || super::tree::cancelled(channel, task) {
        return Standing::Closed;
    }
    if super::pull_wait::current(task).is_some() || super::delivery_review::pending(task) {
        return Standing::Pull;
    }
    if task.goal.state == GoalState::Blocked {
        return Standing::Waits;
    }
    if super::tree::branch(channel, task) {
        return match super::tree::need(channel, task, now_ms) {
            super::tree::Need::Decide { .. } => Standing::Decide,
            _ => Standing::Branch,
        };
    }
    leaf(channel, task, now_ms)
}

pub(super) fn leaf(channel: &Channel, task: &Task, now_ms: i64) -> Standing {
    match task.goal.state {
        GoalState::Done | GoalState::Cancelled => Standing::Closed,
        _ if task.needs_owner || super::remind::come(task, now_ms) => Standing::Waits,
        GoalState::Blocked => Standing::Waits,
        GoalState::Active if quiet_for(task, now_ms) >= HOLD_MS => Standing::Free,
        GoalState::Active => Standing::Held,
        // A condition no clock can see: its planner looks again, nobody starts it.
        GoalState::Open if look_at(task).is_some() => {
            if look_at(task).is_some_and(|at| at > now_ms) { Standing::Later } else { Standing::Decide }
        }
        GoalState::Open => match due_ms(task) {
            Some(due) if due > now_ms => Standing::Later,
            _ if !unmet(channel, task).is_empty() => Standing::After,
            due => {
                // Nobody was asked while other items held it.
                let freed = closed_before(channel, task).filter_map(changed_ms).max();
                let asked_at = due.max(changed_ms(task)).max(freed);
                let waiting = asked_at.is_some_and(|at| now_ms - at < ANSWER_MS);
                // A reply to the hand-out letter can count as taking the
                // item without changing it to Active. Leave its timeout to
                // the hand-out, with the same stale fallback as Active.
                let reserved = task.member_reservation
                    && asked_at.is_some_and(|at| now_ms - at < HOLD_MS);
                if task.assignee.is_some() && (waiting || reserved) {
                    Standing::Asked
                } else {
                    Standing::Free
                }
            }
        },
    }
}

/// The items `me` could start now: first those offered to `me`, then what
/// is good for the owner, then the longest overdue, then the start of the longest chain, then the oldest.
pub fn offers<'a>(channel: &'a Channel, me: &str, now_ms: i64) -> Vec<&'a Task> {
    let mine = |task: &Task| task.assignee.as_deref() == Some(me);
    let mut offers: Vec<&Task> = channel
        .tasks
        .values()
        .filter(|task| match standing(channel, task, now_ms) {
            Standing::Free => true,
            Standing::Asked => mine(task),
            _ => false,
        })
        .collect();
    let (chains, gains) = (chains(channel), gains(channel));
    offers.sort_by_key(|task| {
        let due = due_ms(task).unwrap_or(i64::MAX);
        let chain = chains.get(&task_key(&task.id)).copied().unwrap_or_default();
        (!mine(task), gains.get(&task_key(&task.id)).copied(), due, std::cmp::Reverse(chain), task.goal.since.clone())
    });
    offers
}

/// Whether `me` already has something in hand and needs no more offers.
pub fn busy(channel: &Channel, me: &str, now_ms: i64) -> bool {
    let holds = |task: &Task| {
        task.assignee.as_deref() == Some(me) && standing(channel, task, now_ms) == Standing::Held
    };
    channel.tasks.values().any(holds)
}

fn due_letter(topic: &str, task: &Task, to: &str, free: bool) -> String {
    let (id, due) = (&task.id, task.due.as_deref().unwrap_or_default());
    let set = |rest: &str| {
        format!("goal_set {{\"topic\":\"{topic}\",\"me\":\"{to}\",\"id\":\"{id}\",{rest}}}")
    };
    let end = if free {
        "Nobody has it now.".to_owned()
    } else {
        format!(
            "Not now: {}. Without an answer within an hour anyone may take it.",
            set("\"state\":\"open\",\"due\":\"<new time>\"")
        )
    };
    format!(
        "Shared list \"{topic}\", item {id} was put off until {due} and is due:\n{}\n\nTake it: {}. {end}",
        start_of(&task.goal.text),
        set("\"state\":\"active\""),
    )
}

/// The letters to write now though nobody calls: about due items, one to the member who put the item
/// off, and one to the member of its area when that one did not answer. The
/// nonce names the item and its time, so each is written once.
pub fn due_lines(channel: &Channel, topic: &str, clock: &Clock<'_>) -> Vec<String> {
    let mut letters = follow::silent(channel, topic, clock);
    let mut asked = Vec::new();
    for (key, task) in &channel.tasks {
        if task.goal.state == GoalState::Blocked {
            if super::pull_wait::current(task).is_none() {
                letters.extend(super::blocked::letter(channel, topic, task, clock.now_ms));
            }
            continue;
        }
        if super::remind::come(task, clock.now_ms) && !super::tree::cancelled(channel, task) {
            let clock = Clock { new_id: &format!("{}-remind-{}", clock.new_id, asked.len()), ..*clock };
            let ask = super::remind::ask(task, HERDER);
            asked.extend((!task.needs_owner).then(|| super::task::decide_task(channel, topic, ask, &clock).ok()?.line).flatten());
            continue;
        }
        if let Some((to, text, nonce)) = super::planner::letter(channel, topic, task, clock.now_ms) {
            letters.push((to, text, nonce, About::of(&task.id, true)));
            continue;
        }
        let Some(due) = task.due.as_deref() else { continue };
        let free = match standing(channel, task, clock.now_ms) {
            _ if task.goal.state != GoalState::Open => continue,
            Standing::Asked => false,
            Standing::Free => true,
            _ => continue,
        };
        let to = if free {
            member_for(channel, task.area.as_deref()).filter(|to| Some(to) != task.assignee.as_ref())
        } else {
            task.assignee.clone()
        };
        let Some(to) = to else { continue };
        letters.push((vec![to.clone()], due_letter(topic, task, &to, free), nonce(key, due, free), About::of(&task.id, true)));
    }
    let mut lines = asked;
    for (to, text, nonce, about) in letters {
        let input = PostInput {
            from: HERDER,
            text: &text,
            kind: Kind::Message,
            tag: Some(Tag::Important),
            to,
            reply_to: None,
            paths: vec![],
            ttl_ms: None,
            nonce: Some(&nonce),
            via: Some("due"),
            verified: false,
        };
        let id = format!("{}-{}", clock.new_id, lines.len());
        // A repeated nonce means that the letter is already there.
        if let Some(line) = decide_post(channel, input, clock.now_ms, clock.at, &id).ok().and_then(|decision| marked(decision, about)) {
            lines.push(line);
        }
    }
    lines
}

fn nonce(key: &str, due: &str, free: bool) -> String {
    let stage = if free { "free" } else { "due" };
    format!("{stage}-{}", super::parse::line_id(&format!("{}|{due}", task_key(key))))
}

#[cfg(test)]
#[path = "deferred_tests.rs"]
mod tests;
