//! Put-off work always has a day to come back. What the owner put off
//! (`remind`) comes back to the owner as a question; the rest goes to a
//! planner or an agent (`deferred.rs`).

use super::deferred::{parse_due, waits_for_time};
use super::goal::{GoalLine, GoalState};
use super::owner_ask::OwnerAsk;
use super::task::{Task, TaskLine, start_of};
use chrono::DateTime;

/// How long work is put off when nobody named a day.
const PUT_OFF_DAYS: i64 = 7;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
pub(super) const NOW: &str = "Делаем сейчас";
pub(super) const AGAIN: &str = "Напомнить через неделю";
pub(super) const DROP: &str = "Больше не нужно";

/// Ten in the morning in Moscow of the day that many days later: a reminder must not ring at night.
fn day_after(now_ms: i64, days: i64) -> String {
    let day = DateTime::from_timestamp_millis(now_ms + days * DAY_MS).unwrap_or_default();
    format!("{}T07:00:00Z", day.format("%Y-%m-%d"))
}

/// The owner put it off and its day has come.
pub(super) fn come(task: &Task, now_ms: i64) -> bool {
    task.remind && task.goal.state == GoalState::Open && !waits_for_time(task, now_ms)
}

/// The line with a day when it puts work off without one that is still ahead.
pub(super) fn dated(current: Option<&Task>, line: TaskLine, now_ms: i64) -> (TaskLine, bool) {
    let state = line.goal.state.or(current.map(|task| task.goal.state)).unwrap_or(GoalState::Open);
    let words = line.until.as_deref().or(current.and_then(|task| task.until.as_deref()));
    let remind = line.remind.unwrap_or(current.is_some_and(|task| task.remind));
    let off = remind || words.is_some_and(|words| !words.trim().is_empty());
    let says = line.until.is_some() || line.due.is_some() || line.remind.is_some() || line.goal.state.is_some() || line.goal.note.is_some();
    let asks = line.needs_owner.or(current.map(|task| task.needs_owner)).unwrap_or_default();
    let due = line.due.as_deref().or(current.and_then(|task| task.due.as_deref()));
    let explicit_owner_date = line.owner_due.as_deref().is_some_and(|words| !words.trim().is_empty()) &&
        line.due.as_deref().and_then(parse_due).is_some();
    if explicit_owner_date || state != GoalState::Open || !off || !says || asks || due.and_then(parse_due).is_some_and(|due| due > now_ms) {
        return (line, false);
    }
    let due_by = current.and_then(|task| task.due_by);
    if due_by == Some(super::DueBy::AgentAdvisory) && !line.date_from_goal_set {
        return (line, false);
    }
    let assignee = line.assignee.or_else(|| line.goal.state.map(|_| String::new()));
    (TaskLine { due: Some(day_after(now_ms, PUT_OFF_DAYS)), due_by, assignee, ..line }, true)
}

/// The question that brings it back to the owner.
pub(super) fn ask(task: &Task, from: &str) -> TaskLine {
    let what = task.title.as_deref().unwrap_or_else(|| task.goal.text.lines().next().unwrap_or_default());
    let question = OwnerAsk {
        text: format!("Вы откладывали: {}. Что делаем?", start_of(what).trim_end_matches('.')),
        options: [NOW, AGAIN, DROP].map(Into::into).into(),
        by: task.goal.from.clone(),
    };
    TaskLine { id: task.id.clone(), question: Some(question), goal: GoalLine { from: from.into(), via: Some("due".into()), ..GoalLine::default() }, ..TaskLine::default() }
}

/// Whether herder asked this question about put-off work.
pub(super) fn is_ask(ask: &OwnerAsk) -> bool {
    ask.options == [NOW, AGAIN, DROP]
}

/// What the owner's answer does with put-off work. Words of their own go to
/// whoever filed it; until those are acted on it comes back the next day.
pub(super) fn chosen(answer: &str, line: TaskLine, now_ms: i64) -> TaskLine {
    let put_off = |days| TaskLine {
        due: Some(day_after(now_ms, days)), due_by: Some(super::DueBy::Owner),
        date_from_goal_set: false, remind: Some(true), ..line.clone()
    };
    match answer.trim() {
        NOW => TaskLine {
            due: Some(String::new()),
            until: Some(String::new()),
            remind: Some(false),
            date_from_goal_set: false,
            assignee: Some(String::new()),
            goal: GoalLine { state: Some(GoalState::Open), ..line.goal },
            ..line
        },
        AGAIN => put_off(PUT_OFF_DAYS),
        DROP => TaskLine { goal: GoalLine { state: Some(GoalState::Cancelled), ..line.goal }, ..line },
        _ => put_off(1),
    }
}

#[cfg(test)]
#[path = "remind_tests.rs"]
mod tests;
