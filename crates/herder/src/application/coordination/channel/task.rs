//! Shared to-do items as lines of a topic file. Anyone files one without doing
//! it, a member takes it, and it is closed with a proof. An item is a goal
//! that belongs to the topic instead of a member, so a `task` line is a `goal`
//! line with an id.

use super::deferred::{Standing, parse_due, standing};
use super::decide::{Code, validate_member};
use super::follow;
use super::goal::{Goal, GoalLine, GoalState, check_goal_line, next_goal};
use super::owner_ask::{self, Answered, Choice, OwnerAsk};
use super::model::Channel;
use super::parse::line_id;
use super::plan::{Gain, Size};
use super::trial::Trial;
use serde::{Deserialize, Serialize};

/// The member with this area gets whatever nobody else has declared.
pub const ANY_AREA: &str = "*";
pub const MAX_AREAS: usize = 32;
pub const MAX_AFTER: usize = 32;
/// A condition in words is short: one sentence.
pub const MAX_UNTIL_BYTES: usize = 200;
const MAX_AREA_BYTES: usize = 64;
/// How much of an item's text and check a letter repeats.
const MAX_QUOTED_BYTES: usize = 4096;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskLine {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measure: Option<super::measure::Measure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The part of the work it belongs to; picks who is asked to take it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    /// Who takes it. Empty: nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// It waits for the owner; `question` says for what.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_owner: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<OwnerAsk>,
    /// The owner's answer. It is written as the note, never as itself.
    #[serde(skip)]
    pub choice: Option<Choice>,
    /// The owner's own word to a branch; see owner_say.rs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_said: Option<String>,
    /// Not before this time: until then nobody is asked to do it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// The items to close first; an empty list clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Vec<String>>,
    /// Put off until a condition in words that no clock can see; an empty
    /// string clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// The owner put it off: on its day herder asks the owner; see remind.rs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remind: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Size>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain: Option<Gain>,
    /// The owner wants it now: the hand-out does not wait for the time mark of a limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgent: Option<bool>,
    /// A settings-only line. Empty means the hand-out chooses again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_model: Option<String>,
    /// `from` wants the news of it, or no more of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<bool>,
    /// Written by the hand-out only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<Trial>,
    /// Runs of the hand-out that ended without a result; written by the hand-out only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tries: Option<u32>,
    /// A GPT model refused it as `cyber_policy`: it never goes to a GPT place again.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "withoutGPT")]
    pub without_gpt: Option<bool>,
    /// No mailbox members: this item requires a native session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_only: Option<bool>,
    /// The router's last classification; `none` means no configured kind fit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The model that classified the item. Missing means the filer set `kind`.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "kindBy")]
    pub kind_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "kindReason")]
    pub kind_reason: Option<String>,
    #[serde(flatten)]
    pub goal: GoalLine,
}

fn none_yet(tries: &u32) -> bool {
    *tries == 0
}

/// `goal.from` is who filed it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measure: Option<super::measure::Measure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// A mailed hand-out is reserved even before its recipient confirms it.
    /// Rebuilt from the transfer lines, not from the recipient's name.
    #[serde(skip)]
    pub(crate) member_reservation: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub needs_owner: bool,
    /// What the owner is asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<OwnerAsk>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answered: Option<Answered>,
    /// The owner's own word to a branch, until somebody decides on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_said: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    /// A condition in words; its branch's planner looks at it again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub remind: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<Size>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain: Option<Gain>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub urgent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_model: Option<String>,
    /// Who gets the news of it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub followers: Vec<String>,
    /// First change into the current blocked state, not subsequent notes.
    #[serde(skip)]
    pub blocked_since: Option<String>,
    /// For the comparison of lessons, not for agents.
    #[serde(skip)]
    pub trial: Option<Trial>,
    /// Runs without a result since a member last freed it.
    #[serde(skip_serializing_if = "none_yet")]
    pub tries: u32,
    /// GPT refused it as `cyber_policy`; the hand-out leaves out every GPT place.
    #[serde(skip_serializing_if = "std::ops::Not::not", rename = "withoutGPT")]
    pub without_gpt: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "kindBy")]
    pub kind_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "kindReason")]
    pub kind_reason: Option<String>,
    #[serde(flatten)]
    pub goal: Goal,
}

/// Ids are words people type, so their case does not matter.
pub fn task_key(id: &str) -> String {
    id.trim().to_lowercase()
}

/// The id of an item filed without one: the same text is the same item.
pub fn task_id(text: &str) -> String {
    format!("t-{}", &line_id(text.trim())[2..8])
}

pub fn check_areas(areas: &[String]) -> Result<(), Code> {
    let fine = |area: &String| {
        !area.trim().is_empty()
            && area.len() <= MAX_AREA_BYTES
            && !area.chars().any(char::is_control)
    };
    if areas.len() <= MAX_AREAS && areas.iter().all(fine) {
        Ok(())
    } else {
        Err("invalid_areas")
    }
}

pub fn check_task_line(line: &TaskLine) -> Result<(), Code> {
    check_goal_line(&line.goal)?;
    if let Some(title) = &line.title
        && (title.trim().is_empty() || title.chars().count() > 80
            || title.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')))
    {
        return Err("invalid_title");
    }
    validate_member(&line.id).map_err(|_| "invalid_task_id")?;
    for name in [given(&line.parent), given(&line.lead)].into_iter().flatten() {
        validate_member(name)?;
    }
    if given(&line.level).is_some_and(|v| !matches!(v, "goal" | "direction")) {
        return Err("invalid_level");
    }
    if let Some(measure) = &line.measure {
        measure.check()?;
    }
    if let Some(assignee) = given(&line.assignee) {
        validate_member(assignee)?;
    }
    if given(&line.due).is_some_and(|due| parse_due(due).is_none()) {
        return Err("invalid_due");
    }
    let after = line.after.as_deref().unwrap_or_default();
    if after.len() > MAX_AFTER || after.iter().any(|id| validate_member(id).is_err()) {
        return Err("invalid_after");
    }
    if line.until.as_deref().is_some_and(|until| until.len() > MAX_UNTIL_BYTES || until.chars().any(char::is_control)) {
        return Err("invalid_until");
    }
    line.question.as_ref().map_or(Ok(()), owner_ask::check_ask)?;
    given(&line.area).map_or(Ok(()), |area| check_areas(&[area.into()]))
}

fn given(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// The item after a line, or `None` when there is nothing to change.
pub fn next_task(current: Option<&Task>, line: TaskLine) -> Option<Task> {
    if let Some(model) = &line.worker_model {
        let task = current?;
        return Some(Task {
            worker_model: (!model.is_empty()).then(|| model.clone()),
            urgent: line.urgent.unwrap_or(task.urgent),
            ..task.clone()
        });
    }
    let from = line.goal.from.clone();
    let asked = line.goal.state;
    let freed = asked == Some(GoalState::Open) && !super::super::hand_out::is_hands(&from);
    let text_changed = current.is_some_and(|task| {
        line.goal
            .text
            .as_ref()
            .is_some_and(|text| text != &task.goal.text)
    });
    let followers = follow::followers(current, &line);
    let owner_said = super::owner_say::next(current, &line);
    if let Some(task) = current.filter(|_| follow::no_news(&line)) {
        let title = line.title.as_ref().map_or_else(|| task.title.clone(), |_| given(&line.title).map(Into::into));
        return Some(Task { followers, title, ..task.clone() });
    }
    let goal = match current {
        None => next_goal(
            None,
            GoalLine {
                state: Some(asked.unwrap_or(GoalState::Open)),
                ..line.goal
            },
        )?,
        // New words describe the same item better; they do not start another.
        Some(task) => {
            let text = line.goal.text;
            let mut goal = next_goal(
                Some(&task.goal),
                GoalLine {
                    text: None,
                    ..line.goal
                },
            )?;
            goal.text = text.unwrap_or(goal.text);
            goal
        }
    };
    let holder = current.and_then(|task| task.assignee.as_deref());
    let assignee = match (&line.assignee, asked) {
        (Some(_), _) => given(&line.assignee),
        (None, Some(GoalState::Active)) => Some(from.as_str()),
        // Who puts work off knows it best and is asked first when it is due.
        (None, Some(GoalState::Open)) => given(&line.due).map(|_| from.as_str()),
        (None, Some(_)) => holder.or(Some(from.as_str())),
        (None, None) => holder,
    };
    // The hand-out transfers an active hands item with an open, explicit
    // self-assignment in the recipient's name (so no automatic letter fires).
    let member_reservation = assignee.is_some_and(|to| {
        current.is_some_and(|task| {
            (task.assignee.as_deref() == Some(to) && task.member_reservation)
                || (asked == Some(GoalState::Open)
                    && line.assignee.is_some()
                    && to == from.as_str()
                    && task.goal.state == GoalState::Active
                    && task.assignee.as_deref().is_some_and(super::super::hand_out::is_hands)
                    && !super::super::hand_out::is_hands(to))
        })
    });
    let tries = line.tries.unwrap_or(if freed { 0 } else { current.map_or(0, |task| task.tries) });
    let kept = |new: &Option<String>, old: Option<String>| match new {
        Some(_) => given(new).map(Into::into),
        None => old,
    };
    let waits = current.is_some_and(|task| task.needs_owner);
    let needs_owner =
        goal.state.open() && line.needs_owner.unwrap_or(waits && asked != Some(GoalState::Active));
    let kind_set = line.kind.is_some();
    let new_kind = line.kind.clone().or_else(|| current.and_then(|task| {
        (!text_changed || task.kind_by.is_none()).then(|| task.kind.clone()).flatten()
    }));
    let new_kind_by = if kind_set { line.kind_by.clone() } else { line.kind_by.clone().or_else(|| current.and_then(|task| {
        (!text_changed || task.kind_by.is_none()).then(|| task.kind_by.clone()).flatten()
    })) };
    let new_kind_reason = if kind_set { line.kind_reason.clone() } else { line.kind_reason.clone().or_else(|| current.and_then(|task| {
        (!text_changed || task.kind_by.is_none()).then(|| task.kind_reason.clone()).flatten()
    })) };
    Some(Task {
        id: current.map_or(line.id, |task| task.id.clone()),
        title: kept(&line.title, current.and_then(|task| task.title.clone())),
        area: kept(&line.area, current.and_then(|task| task.area.clone())),
        parent: kept(&line.parent, current.and_then(|task| task.parent.clone())),
        level: kept(&line.level, current.and_then(|task| task.level.clone())),
        lead: kept(&line.lead, current.and_then(|task| task.lead.clone())),
        measure: super::measure::next_measure(current, line.measure),
        assignee: assignee.map(Into::into),
        member_reservation,
        tries,
        due: kept(&line.due, current.and_then(|task| task.due.clone())),
        after: line.after.unwrap_or_else(|| current.map_or(vec![], |task| task.after.clone())),
        until: kept(&line.until, current.and_then(|task| task.until.clone())),
        remind: goal.state == GoalState::Open && line.remind.unwrap_or(current.is_some_and(|task| task.remind)),
        cwd: line.cwd.or_else(|| current.and_then(|task| task.cwd.clone())),
        size: line.size.or(current.and_then(|task| task.size)),
        gain: line.gain.or(current.and_then(|task| task.gain)),
        urgent: line.urgent.unwrap_or_else(|| current.is_some_and(|task| task.urgent)),
        worker_model: current.and_then(|task| task.worker_model.clone()),
        followers,
        blocked_since: (goal.state == GoalState::Blocked).then(|| {
            match current.filter(|task| task.goal.state == GoalState::Blocked) {
                Some(task) => task.blocked_since.clone(),
                None => goal.at.clone(),
            }
        }).flatten(),
        trial: line.trial.or_else(|| current.and_then(|task| task.trial.clone())),
        without_gpt: line.without_gpt.unwrap_or_else(|| current.is_some_and(|task| task.without_gpt)),
        native_only: line.native_only.unwrap_or_else(|| current.is_some_and(|task| task.native_only)),
        kind: new_kind,
        kind_by: new_kind_by,
        kind_reason: new_kind_reason,
        needs_owner,
        answered: owner_ask::answered(current, goal.note.as_deref(), needs_owner, goal.state.open()),
        question: owner_ask::question(current, line.question, needs_owner),
        owner_said,
        goal,
    })
}

/// Who is asked to take an item of this area.
pub fn member_for(channel: &Channel, area: Option<&str>) -> Option<String> {
    let has = |wanted: &str| {
        channel
            .members
            .values()
            .find(|member| {
                let areas = member.areas.iter().flatten();
                areas.into_iter().any(|a| task_key(a) == task_key(wanted))
            })
            .map(|member| member.from.clone())
    };
    area.and_then(has).or_else(|| has(ANY_AREA))
}

/// The start of a text that may be too long for a letter.
pub(super) fn start_of(text: &str) -> String {
    let end = text.floor_char_boundary(MAX_QUOTED_BYTES);
    if end == text.len() {
        return text.into();
    }
    format!("{}… (the rest is in goal_list)", &text[..end])
}

mod decision;
pub use decision::{Clock, decide_task};
#[cfg(test)]
pub(super) use decision::TaskDecision;

#[cfg(test)]
#[path = "task_tests.rs"]
mod tests;
