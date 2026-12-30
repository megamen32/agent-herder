//! A spare topic place can buy a review of work that would otherwise wait.

use super::deferred::waits_for_time;
use super::plan::unmet;
use super::{parse_due, standing, tree, Channel, GoalState, Standing, Task, MAX_TEXT_BYTES};
use std::cmp::Reverse;
use std::fmt::Write;

const REVIEW_MS: i64 = 6 * 60 * 60 * 1000;

pub(in crate::application::coordination) fn plannable(channel: &Channel, task: &Task) -> bool {
    task.until.is_some() || tree::branch(channel, task)
}

/// The scan and the locked claim both check the branch and its candidates.
pub(super) fn candidates<'a>(channel: &'a Channel, direction: &Task, now_ms: i64) -> Vec<&'a Task> {
    let last = direction.goal.at.as_deref().and_then(parse_due);
    let since = direction.goal.since.as_deref().and_then(parse_due);
    // Filing the direction is not a decision. A later change of its own line
    // is, even if a descendant has changed since then.
    let recently_decided =
        last > since && last.is_some_and(|at| now_ms.saturating_sub(at) < REVIEW_MS);
    if direction.level.as_deref() != Some("direction")
        || direction.goal.state != GoalState::Open
        || direction.lead.is_some()
        || direction.assignee.is_some()
        || direction.remind
        || direction.question.is_some()
        || recently_decided
        || tree::need(channel, direction, now_ms) != tree::Need::Moving
    {
        return Vec::new();
    }

    let mut put_off = Vec::new();
    let mut pending = tree::children(channel, direction);
    while let Some(task) = pending.pop() {
        // A nested direction is reviewed separately; do not go around its lead.
        if task.goal.state == GoalState::Cancelled
            || task.level.as_deref() == Some("direction")
            || task.lead.is_some()
        {
            continue;
        }
        pending.extend(tree::children(channel, task));
        if task.goal.state == GoalState::Open
            && !task.remind
            && !task.needs_owner
            && task.question.is_none()
            && task.assignee.is_none()
            && waits_for_time(task, now_ms)
            && unmet(channel, task).is_empty()
        {
            put_off.push(task);
        }
    }
    put_off
}

pub(in crate::application::coordination) struct Review<'a> {
    pub direction: &'a Task,
    pub put_off: Vec<&'a Task>,
    without_size: Vec<&'a Task>,
}

pub(in crate::application::coordination) fn choose(
    channel: &Channel,
    now_ms: i64,
) -> Option<Review<'_>> {
    let (direction, put_off) = channel
        .tasks
        .values()
        .filter_map(|task| {
            let put_off = candidates(channel, task, now_ms);
            (!put_off.is_empty()).then_some((task, put_off))
        })
        .min_by_key(|(_, put_off)| Reverse(put_off.len()))?;
    let without_size = channel
        .tasks
        .values()
        .filter(|task| {
            task.size.is_none()
                && task.assignee.is_none()
                && !task.remind
                && task.question.is_none()
                && standing(channel, task, now_ms) == Standing::Free
        })
        .collect();
    Some(Review {
        direction,
        put_off,
        without_size,
    })
}

fn append_rows(text: &mut String, tasks: &[&Task], budget: usize, put_off: bool) {
    let limit = text.len() + budget;
    let more = "… see goal_list for more.\n";
    for task in tasks {
        let snippet = |s: &str| {
            let first = s.lines().next().unwrap_or_default();
            if first.len() <= 240 {
                first.to_owned()
            } else {
                format!("{}…", &first[..first.floor_char_boundary(240)])
            }
        };
        let mut row = format!("- {}: {}", task.id, snippet(&task.goal.text));
        if put_off {
            let _ = write!(
                row,
                " — until: {}; due: {}; note: {}",
                task.until.as_deref().unwrap_or("none"),
                task.due.as_deref().unwrap_or("none"),
                snippet(task.goal.note.as_deref().unwrap_or("none"))
            );
        }
        if text.len() + row.len() + 1 + more.len() > limit {
            text.push_str(more);
            break;
        }
        text.push_str(&row);
        text.push('\n');
    }
}

impl Review<'_> {
    pub(in crate::application::coordination) fn prompt(&self, topic: &str) -> String {
        let id = &self.direction.id;
        let mut text = format!(
            r#"{id}: review put-off work in the shared list "{topic}" — places are free.

Use goal_list to check the current state before changing any item. Use goal_set with topic "{topic}" and your member name (the active assignee of {id}). Do not write code or open PRs.
- Look at the put-off items below {id}. Start up to ten whose only reason for waiting was order, time or priority: set state "open", size ("S", "M" or "L"), assignee "", until "", and due "". Set an absolute cwd if the topic has no folder.
- Close work that is already done only with proof in note. Join duplicates under one canonical item and record its id on each duplicate. Leave alone work that waits for the owner, a named outside event or a real date; if unsure, do not release it.
- Also size the free, unassigned items without a size anywhere in this topic: set size ("S", "M" or "L"), and an absolute cwd if the topic has no folder. Do not assign them or change their state.
- Answer outcome done with the decision in result, or not_done with the reason.
"#
        );
        let off = "\nPut-off items to review:\n";
        let sizes = "\nFree items without a size or assignee:\n";
        let budget = MAX_TEXT_BYTES.saturating_sub(text.len() + off.len() + sizes.len());
        text.push_str(off);
        let before = text.len();
        let off_budget = if self.without_size.is_empty() {
            budget
        } else {
            budget / 2
        };
        append_rows(&mut text, &self.put_off, off_budget, true);
        let used = text.len() - before;
        if !self.without_size.is_empty() {
            text.push_str(sizes);
            append_rows(
                &mut text,
                &self.without_size,
                budget.saturating_sub(used),
                false,
            );
        }
        text
    }
}
