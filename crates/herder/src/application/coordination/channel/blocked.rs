//! Pure admission and application of a blocked-item decision. A short lease
//! lives in the topic log, not in a model session or a mailbox recipient.
use super::{
    key_hash, task_key, Channel, Clock, Code, GoalLine, GoalState, OwnerAsk, Size, Task, TaskLine,
};
use serde::{Deserialize, Serialize};

pub const REVIEWER: &str = "herder-review-";
const MINUTE: i64 = 60_000;
pub(super) const LEASE_MS: i64 = 12 * MINUTE;
const RETRY_NOTE: &str = "\n\nBlocked review: ";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Review {
    pub worker: Option<String>,
    pub attempt: u32,
    pub next_ms: i64,
    pub lease_ms: i64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Decision {
    Free {
        note: String,
    },
    Close {
        note: String,
    },
    Split {
        note: String,
        children: Vec<Child>,
    },
    After {
        note: String,
        dependency: String,
    },
    Ask {
        note: String,
        question: String,
        options: Vec<String>,
    },
    Defer {
        note: String,
        condition: String,
        #[serde(default)]
        review_in_minutes: Option<u16>,
    },
    Retry {
        note: String,
    },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Child {
    text: String,
    title: String,
    size: Size,
}

pub fn owner_question(task: &Task) -> bool {
    task.needs_owner
        && task
            .question
            .as_ref()
            .is_some_and(|q| !q.text.trim().is_empty() && !q.options.is_empty())
}

fn reviewable(channel: &Channel, task: &Task) -> bool {
    task.goal.state == GoalState::Blocked
        && !owner_question(task)
        && !super::tree::cancelled(channel, task)
}

pub fn eligible(channel: &Channel, task: &Task, now_ms: i64) -> bool {
    reviewable(channel, task)
        && task
            .blocked_review
            .as_ref()
            .is_none_or(|review| now_ms >= review.next_ms)
}

/// A note edit, changed ownership, a human answer, or a new blocked episode
/// invalidates an in-flight answer. The internal lease itself is not a brief edit.
pub fn revision(task: &Task) -> String {
    key_hash(&serde_json::to_string(&(task, &task.blocked_since)).expect("task serializes"))
}

fn backoff(attempt: u32) -> i64 {
    (2 * MINUTE * (1 << attempt.saturating_sub(1).min(4))).min(30 * MINUTE)
}

pub fn claim(
    channel: &Channel,
    task: &Task,
    me: &str,
    version: &str,
    now_ms: i64,
) -> Option<TaskLine> {
    if !eligible(channel, task, now_ms) || version != revision(task) {
        return None;
    }
    let attempt = task
        .blocked_review
        .as_ref()
        .map_or(1, |r| r.attempt.saturating_add(1));
    let lease_ms = now_ms.saturating_add(LEASE_MS);
    Some(TaskLine {
        id: task.id.clone(),
        goal: GoalLine {
            from: me.into(),
            ..GoalLine::default()
        },
        blocked_review: Some(Review {
            worker: Some(me.into()),
            attempt,
            lease_ms,
            next_ms: lease_ms.saturating_add(backoff(attempt)),
        }),
        ..TaskLine::default()
    })
}

pub fn can_answer(channel: &Channel, task: &Task, me: &str, version: &str, now_ms: i64) -> bool {
    reviewable(channel, task)
        && task
            .blocked_review
            .as_ref()
            .is_some_and(|r| r.worker.as_deref() == Some(me) && now_ms < r.lease_ms)
        && revision(task) == version
}

fn dependency(channel: &Channel, task: &Task, id: &str) -> Option<Vec<String>> {
    let candidate = channel.tasks.get(&task_key(id))?;
    if !candidate.goal.state.open() || super::tree::cancelled(channel, candidate) {
        return None;
    }
    let key = task_key(&candidate.id);
    let mut after = task.after.clone();
    if !after.iter().any(|id| task_key(id) == key) {
        after.push(candidate.id.clone());
    }
    let mut changed = task.clone();
    changed.after.clone_from(&after);
    super::plan::unmet(channel, &changed)
        .iter()
        .any(|before| task_key(&before.id) == key)
        .then_some(after)
}

fn retry_line(task: &Task, mut line: TaskLine, note: String, now_ms: i64) -> TaskLine {
    let attempt = task.blocked_review.as_ref().map_or(1, |r| r.attempt);
    let original = task.goal.note.as_deref().unwrap_or_default();
    let original = if original.starts_with(RETRY_NOTE.trim_start()) {
        ""
    } else {
        original.split(RETRY_NOTE).next().unwrap_or_default()
    };
    let max = super::MAX_TEXT_BYTES.saturating_sub(RETRY_NOTE.len() + note.len());
    let original = &original[..original.floor_char_boundary(original.len().min(max))];
    line.goal.note = Some(format!("{original}{RETRY_NOTE}{note}"));
    line.blocked_review = Some(Review {
        attempt,
        next_ms: now_ms.saturating_add(backoff(attempt)),
        ..Review::default()
    });
    line
}

fn children(
    channel: &Channel,
    task: &Task,
    me: &str,
    at: &str,
    parts: Vec<Child>,
) -> Result<Vec<TaskLine>, Code> {
    if !(2..=6).contains(&parts.len()) {
        return Err("blocked_review_invalid_children");
    }
    let mut ids = std::collections::BTreeSet::new();
    parts
        .into_iter()
        .map(|part| {
            let text = part.text.trim();
            let fingerprint = key_hash(&format!("{}|{text}", task.id));
            let id = format!("split-{}", &fingerprint[..16]);
            if text.is_empty() || channel.tasks.contains_key(&id) || !ids.insert(id.clone()) {
                return Err("blocked_review_invalid_children");
            }
            let line = TaskLine {
                id,
                title: Some(part.title),
                size: Some(part.size),
                parent: Some(task.id.clone()),
                assignee: Some(String::new()),
                cwd: task.cwd.clone(),
                after: Some(task.after.clone()),
                goal: GoalLine {
                    from: me.into(),
                    text: Some(text.into()),
                    at: Some(at.into()),
                    ..GoalLine::default()
                },
                ..TaskLine::default()
            };
            super::task::check_task_line(&line)?;
            Ok(line)
        })
        .collect()
}

/// Apply one structured answer. The shell saves all generated lines together
/// under the topic lock; malformed or stale requests cannot partially split work.
pub fn decide(
    channel: &Channel,
    task: &Task,
    answer: Decision,
    me: &str,
    clock: &Clock<'_>,
) -> Result<Vec<TaskLine>, Code> {
    let note = match &answer {
        Decision::Free { note }
        | Decision::Close { note }
        | Decision::Split { note, .. }
        | Decision::After { note, .. }
        | Decision::Ask { note, .. }
        | Decision::Defer { note, .. }
        | Decision::Retry { note } => note.trim(),
    };
    if note.is_empty() || note.len() > super::MAX_TEXT_BYTES.saturating_sub(RETRY_NOTE.len()) {
        return Err("blocked_review_invalid_note");
    }
    let mut line = TaskLine {
        id: task.id.clone(),
        goal: GoalLine {
            from: me.into(),
            at: Some(clock.at.into()),
            note: Some(note.into()),
            ..GoalLine::default()
        },
        ..TaskLine::default()
    };
    if let Decision::Retry { .. } = answer {
        return Ok(vec![retry_line(task, line, note.into(), clock.now_ms)]);
    }
    line.goal.state = Some(GoalState::Open);
    line.assignee = Some(String::new());
    line.due = Some(String::new());
    line.until = Some(String::new());
    line.needs_owner = Some(false);
    line.remind = Some(false);
    line.tries = Some(0);
    line.size = task.size.or(Some(Size::M));
    let mut split = vec![];
    match answer {
        Decision::Free { .. } => {}
        Decision::Close { .. } => {
            line.goal.state = Some(GoalState::Done);
            line.size = None;
        }
        Decision::Split {
            children: parts, ..
        } => {
            split = children(channel, task, me, clock.at, parts)?;
            if task.level.is_none() {
                line.level = Some("direction".into());
            }
        }
        Decision::After { dependency: id, .. } => {
            line.after =
                Some(dependency(channel, task, &id).ok_or("blocked_review_invalid_dependency")?);
        }
        Decision::Ask {
            question, options, ..
        } => {
            if question.trim().is_empty() || options.len() < 2 {
                return Err("blocked_review_invalid_question");
            }
            line.goal.state = Some(GoalState::Blocked);
            line.question = Some(OwnerAsk {
                text: question,
                options,
                by: me.into(),
            });
            line.needs_owner = Some(true);
        }
        Decision::Defer {
            condition,
            review_in_minutes,
            ..
        } => {
            if condition.trim().is_empty() {
                return Err("blocked_review_invalid_condition");
            }
            let at = clock
                .now_ms
                .saturating_add(i64::from(review_in_minutes.unwrap_or(60).clamp(5, 1440)) * MINUTE);
            line.due = Some(
                chrono::DateTime::from_timestamp_millis(at)
                    .ok_or("invalid_due")?
                    .to_rfc3339(),
            );
            line.until = Some(condition);
        }
        Decision::Retry { .. } => unreachable!(),
    }
    super::task::check_task_line(&line)?;
    let mut lines = vec![line];
    lines.extend(split);
    Ok(lines)
}

#[cfg(test)]
#[path = "blocked_tests.rs"]
mod tests;
