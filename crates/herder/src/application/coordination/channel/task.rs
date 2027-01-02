//! Shared to-do items as lines of a topic file. Anyone files one without doing
//! it, a member takes it, and it is closed with a proof. An item is a goal
//! that belongs to the topic instead of a member, so a `task` line is a `goal`
//! line with an id.

use super::deferred::{ANSWER_MS, Standing, parse_due, quiet_for, standing};
use super::decide::{Code, PostDecision, PostInput, decide_post, validate_member};
use super::follow;
use super::gather::{self, About};
use super::goal::{Goal, GoalLine, GoalState, check_goal_line, next_goal};
use super::owner_ask::{self, Answered, Choice, OwnerAsk};
use super::model::{Channel, Entry, Kind};
use super::parse::{line_id, render_entry};
use super::plan::{Gain, Size, released, results, starter, waited_for};
use super::tag::Tag;
use super::trial::Trial;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pull_wait: Option<super::pull_wait::PullWait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) delivery_review: Option<super::delivery_review::Review>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) review_words: Option<String>,
    /// The hand-out's own look-again time, not a requested deferral.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub due_for_hand_out: bool,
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
    #[serde(skip)]
    pub(crate) pull_wait: Option<super::pull_wait::PullWait>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferred_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) delivery_review: Option<super::delivery_review::Review>,
    #[serde(skip)]
    pub(crate) review_words: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub due_for_hand_out: bool,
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
    /// The last member who returned this item; hand-out skips it for the next route.
    #[serde(skip)]
    pub returned_by: Option<String>,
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
    let due = line.due.clone().or_else(|| current.and_then(|t| t.due.clone()));
    let until = line.until.clone().or_else(|| current.and_then(|t| t.until.clone()));
    let deferred_by = super::deferred::author(current, &line, due.as_deref(), until.as_deref());
    let reopened = current.is_some_and(|t| !t.goal.state.open() && asked.is_some_and(GoalState::open));
    let check_changed = current.is_some_and(|t| line.goal.check.as_ref().is_some_and(|check| (!check.trim().is_empty()).then_some(check.as_str()) != t.goal.check.as_deref()));
    let scope_changed = check_changed || text_changed;
    let mut pull_wait = line.pull_wait.clone().or_else(|| {
        let t = current.filter(|_| !reopened)?;
        (line.goal.state.is_none_or(|s| s == t.goal.state) && line.until.is_none()
            || t.pull_wait.as_ref().is_some_and(super::pull_wait::kept_during_work) && asked != Some(GoalState::Cancelled))
            .then(|| t.pull_wait.clone()).flatten()
    });
    let mut goal = match current {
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
    // A previous acceptance receipt belongs to the old criterion; retain the
    // PR identity and actual revision, but require a new check on that path.
    if scope_changed && line.pull_wait.is_none() {
        if let Some(wait) = &mut pull_wait
            && matches!(wait.stage, super::pull_wait::Stage::Verify | super::pull_wait::Stage::Proved)
        {
            wait.stage = if wait.live_revision.is_some() {
                super::pull_wait::Stage::Live
            } else {
                super::pull_wait::Stage::Acceptance
            };
        }
        // No-rollout receipts also belong to the old criterion.
        goal.note = goal.note.map(|note| note.lines().filter(|l| {
            let l = l.trim();
            !l.starts_with("Live check passed on ") && !l.starts_with("Check passed on delivered path:")
                && !l.starts_with("Delivery proved")
        }).collect::<Vec<_>>().join("\n"));
    }
    let holder = current.and_then(|task| task.assignee.as_deref());
    let assigned = given(&line.assignee);
    let due = given(&line.due);
    // Keep the member who returned the item across a temporary hand-out claim. It
    // is not a new member accepting the item.
    let hands = super::super::hand_out::is_hands;
    let returned_by = if freed && holder == Some(from.as_str()) && assigned.is_none() && due.is_none() {
        Some(from.clone())
    } else if assigned.is_some_and(|to| !hands(to))
        || (!hands(&from) && (asked == Some(GoalState::Active) || due.is_some()))
    {
        None
    } else {
        current.and_then(|task| task.returned_by.clone())
    };
    let assignee = match (&line.assignee, asked) {
        (Some(_), _) => assigned,
        (None, Some(GoalState::Active)) => Some(from.as_str()),
        // Who puts work off knows it best and is asked first when it is due.
        (None, Some(GoalState::Open)) => due.map(|_| from.as_str()),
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
        deferred_by,
        pull_wait,
        delivery_review: line.delivery_review.or_else(|| current.filter(|_| !reopened && !scope_changed).and_then(|t| t.delivery_review.clone())),
        // The quote is provenance, not the verdict. Changing the criterion
        // requires a fresh verdict without losing the owner's original words.
        review_words: line.review_words.or_else(|| current.filter(|_| !reopened && !text_changed).and_then(|t| t.review_words.clone())),
        due: kept(&line.due, current.and_then(|task| task.due.clone())),
        due_for_hand_out: match &line.due {
            Some(_) => line.due_for_hand_out && given(&line.due).is_some(),
            None => current.is_some_and(|task| task.due_for_hand_out),
        },
        after: line.after.unwrap_or_else(|| current.map_or(vec![], |task| task.after.clone())),
        until: kept(&line.until, current.and_then(|task| task.until.clone())),
        remind: goal.state == GoalState::Open && line.remind.unwrap_or(current.is_some_and(|task| task.remind)),
        cwd: line.cwd.or_else(|| current.and_then(|task| task.cwd.clone())),
        size: line.size.or(current.and_then(|task| task.size)),
        gain: line.gain.or(current.and_then(|task| task.gain)),
        urgent: line.urgent.unwrap_or_else(|| current.is_some_and(|task| task.urgent)),
        followers,
        blocked_since: (goal.state == GoalState::Blocked).then(|| {
            match current.filter(|task| task.goal.state == GoalState::Blocked) {
                Some(task) => task.blocked_since.clone(),
                None => goal.at.clone(),
            }
        }).flatten(),
        trial: line.trial.or_else(|| current.and_then(|task| task.trial.clone())),
        without_gpt: line.without_gpt.unwrap_or_else(|| current.is_some_and(|task| task.without_gpt)),
        returned_by,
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

/// Who works on it now; taking it away or freeing it needs an explicit `assignee`.
fn held_by<'a>(channel: &Channel, current: Option<&'a Task>, line: &TaskLine, now_ms: i64) -> Option<&'a str> {
    let task = current.filter(|task| standing(channel, task, now_ms) != Standing::Free)?;
    let working = matches!(task.goal.state, GoalState::Active | GoalState::Blocked);
    let moves = matches!(line.goal.state, Some(GoalState::Active | GoalState::Open));
    let taking = moves && line.assignee.is_none();
    // A worker of the hand-out holds it for its run: a late answer of the one
    // it was taken back from neither closes nor changes it.
    let says = line.goal.state.is_some() || line.goal.note.is_some();
    let hands = |holder: &str| super::super::hand_out::is_hands(holder) && says && line.assignee.is_none();
    let reserved = task.member_reservation && says && line.assignee.is_none();
    task.assignee
        .as_deref()
        .filter(|holder| (reserved || (working && (taking || hands(holder)))) && *holder != line.goal.from)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDecision {
    pub task: Task,
    /// This change saved herder's default date for put-off work.
    pub defaulted_due: bool,
    /// Somebody else is on it, so nothing changed.
    pub held_by: Option<String>,
    /// Who gets a letter about it.
    pub asked: Option<String>,
    /// The items that waited only for this one and may start now.
    pub released: Vec<String>,
    /// Who gets the news, of those that follow it.
    pub told: Vec<String>,
    /// Every `to` of the letters written, as named: whom the change reaches.
    pub reached: Vec<String>,
    /// The lines to append.
    pub line: Option<String>,
}

pub struct Clock<'a> {
    pub now_ms: i64,
    pub at: &'a str,
    pub new_id: &'a str,
}

/// Closing needs the proof in the same call: an older note tells of the work
/// on the way, not of its end.
fn lacks_proof(current: Option<&Task>, line: &TaskLine) -> bool {
    let closed = current.is_some_and(|task| task.goal.state == GoalState::Done);
    line.goal.state == Some(GoalState::Done) && !closed && given(&line.goal.note).is_none()
}

/// The start of a text that may be too long for a letter.
pub(super) fn start_of(text: &str) -> String {
    let end = text.floor_char_boundary(MAX_QUOTED_BYTES);
    if end == text.len() {
        return text.into();
    }
    format!("{}… (the rest is in goal_list)", &text[..end])
}

fn letter(topic: &str, task: &Task, to: &str) -> String {
    let check = task
        .goal
        .check
        .as_ref()
        .map_or(String::new(), |check| format!("\nDone when: {}", start_of(check)));
    format!(
        "Shared list \"{topic}\", item {id} is for you:\n{text}{check}\n\nTake it: goal_set {{\"topic\":\"{topic}\",\"me\":\"{to}\",\"id\":\"{id}\",\"state\":\"active\"}}. Cannot take it: state open, and the reason in note.{how}",
        how = follow::how_to_tell(topic, task, to),
        id = task.id,
        text = start_of(&task.goal.text),
    )
}

/// Tells whoever filed the item that it closed: id, the result with the PR,
/// and the one way back. It assigns no checking task.
fn check_letter(topic: &str, task: &Task, by: &str) -> String {
    let said = |name: &str, text: &Option<String>| {
        let text = text.as_ref().map(|text| start_of(text));
        text.map_or(String::new(), |text| format!("\n{name}: {text}"))
    };
    format!(
        "Shared list \"{topic}\": {by} closed the item {id} that you filed:\n{text}{proof}{check}\n\nThis is a claim: check it yourself. When the result does not hold: goal_set {{\"topic\":\"{topic}\",\"me\":\"{author}\",\"id\":\"{id}\",\"state\":\"open\",\"assignee\":\"{by}\",\"note\":\"what is wrong\"}}.",
        id = task.id,
        text = start_of(&task.goal.text),
        proof = said("Proof given", &task.goal.note),
        check = said("Done when", &task.goal.check),
        author = task.goal.from,
    )
}

/// An explicit release for new work drops only the hand-out's own timer.
fn clears_hand_out_due(current: Option<&Task>, line: &TaskLine) -> bool {
    current.is_some_and(|task| task.due_for_hand_out)
        && line.goal.state == Some(GoalState::Open)
        && line.assignee.is_some()
        && given(&line.assignee).is_none()
        && line.due.is_none()
}

/// Decides a change of a shared item. An item nobody holds is offered to the
/// member of its area by a letter, which is what wakes that member.
pub fn decide_task(
    channel: &Channel,
    topic: &str,
    mut line: TaskLine,
    clock: &Clock<'_>,
) -> Result<TaskDecision, Code> {
    let filed = line.id.trim().is_empty();
    if filed {
        line.id = task_id(line.goal.text.as_deref().ok_or("empty_text")?);
    }
    line.id = line.id.trim().into();
    check_task_line(&line)?;
    let current = channel.tasks.get(&task_key(&line.id));
    let line = super::owner_say::said(channel, current, line)?;
    let late = owner_ask::too_late(current, &line);
    // A follower's call changes nothing else, but one that asks or answers does.
    let mut line = if line.question.is_some() || line.choice.is_some() {
        owner_ask::settled(current, line, clock.now_ms)
    } else {
        follow::as_follower(current, line)
    };
    if clears_hand_out_due(current, &line) {
        // Record the clear explicitly so rereads do not reinterpret older lines.
        line.due = Some(String::new());
    }
    let (mut line, defaulted_due) = super::remind::dated(current, line, clock.now_ms);
    // An answer became the note, which has the limit of any other text.
    check_goal_line(&line.goal)?;
    let unchanged = |held_by: Option<&str>| {
        current.map(|task| TaskDecision {
            task: task.clone(),
            defaulted_due: false,
            held_by: held_by.map(Into::into),
            asked: None,
            released: vec![],
            told: vec![],
            reached: vec![],
            line: None,
        })
    };
    let refiled = filed && line.follow.is_none() && current.is_some_and(|task| task.goal.state.open());
    // Two scans can pick different branches before either workflow takes the lock.
    if line.goal.state == Some(GoalState::Active) && super::super::hand_out::is_hands(&line.goal.from)
        && let Some(branch) = current.filter(|t| super::tree::branch(channel, t))
        && branch.assignee.as_ref() != Some(&line.goal.from) {
        let other = channel.tasks.values().find(|t| t.goal.state == GoalState::Active
            && t.assignee.as_deref().is_some_and(super::super::hand_out::is_hands) && super::tree::branch(channel, t));
        if let Some(holder) = other.and_then(|t| t.assignee.as_deref()) {
            return Ok(unchanged(Some(holder)).unwrap());
        }
        if standing(channel, branch, clock.now_ms) != Standing::Decide || !super::planner::ready(channel, topic, branch, clock.now_ms) {
            return Ok(unchanged(Some(&branch.goal.from)).unwrap());
        }
    }
    // A scan can select the item just before a worker reports its PR.
    if line.goal.state == Some(GoalState::Active)
        && super::super::hand_out::is_hands(&line.goal.from)
        && current.is_some_and(|task| standing(channel, task, clock.now_ms) == Standing::Pull)
    {
        return Ok(unchanged(Some(super::deferred::HERDER)).unwrap());
    }
    let holder = held_by(channel, current, &line, clock.now_ms);
    if (refiled || holder.is_some() || late || follow::missed(current, &line))
        && let Some(answer) = unchanged(holder)
    {
        return Ok(answer);
    }
    if current.is_some() && lacks_proof(current, &line) {
        return Err("proof_required_in_note");
    }
    super::delivery_review::gate(channel, current, &mut line)?;
    let from = line.goal.from.clone();
    let mut next = next_task(current, line.clone()).ok_or("task_not_found")?;
    // A closed item that is filed again is as new.
    let known = current.filter(|task| task.goal.state.open());
    let ordinary = !super::tree::branch(channel, &next) && !super::tree::cancelled(channel, &next);
    if ordinary && known.is_none() && next.goal.state == GoalState::Open && next.assignee.is_none() && line.assignee.is_none() {
        // Offered, not taken: the state stays open and anyone may start it.
        line.assignee = member_for(channel, next.area.as_deref());
        next.assignee = line.assignee.clone();
    }
    let same = current.is_some_and(|task| {
        let goal = Goal {
            at: task.goal.at.clone(),
            ..next.goal.clone()
        };
        *task == Task { goal, ..next.clone() }
    });
    // Saying again that it is in work keeps the item from becoming free.
    let renews = line.goal.state == Some(GoalState::Active)
        && current.is_some_and(|task| quiet_for(task, clock.now_ms) >= ANSWER_MS);
    if same && !renews && let Some(answer) = unchanged(None) {
        return Ok(answer);
    }
    // An edit may free an item whose assignee was not told of it yet.
    let held = known.is_some_and(|task| matches!(standing(channel, task, clock.now_ms), Standing::After | Standing::Pull));
    let blocked = next.goal.state == GoalState::Blocked;
    let asked = next
        .assignee
        .clone()
        .filter(|to| ordinary && !blocked && *to != from && next.goal.state.open())
        // Its letter comes when it is due, or when the items before it are closed.
        .filter(|_| {
            line.goal.via.as_deref() == Some("pull-repair")
                || !matches!(standing(channel, &next, clock.now_ms), Standing::Later | Standing::After | Standing::Pull)
        })
        .filter(|to| held || known.and_then(|task| task.assignee.as_ref()) != Some(to));
    let closed = known.is_some() && next.goal.state == GoalState::Done && next.goal.from != from;
    // Whoever builds on it will see whether it holds; the author hears of the
    // end of the chain, not of every step.
    let closed = closed && !waited_for(channel, &next.id);
    let news = current.filter(|_| standing(channel, &next, clock.now_ms) != Standing::Pull)
        .and_then(|task| follow::news(topic, task, &next, &from));
    let told = news.as_ref().map_or(vec![], |(to, _)| to.clone());
    // An author who follows gets the proof with the news.
    let closed = closed && !told.contains(&next.goal.from);
    // Somebody else said that it is being done; it was not handed over.
    let doing = next.goal.state == GoalState::Active && known.is_none_or(|task| task.assignee.is_none());
    let mail = match &asked {
        Some(to) if doing => Some((to.clone(), follow::worker_letter(topic, &next, &from, to))),
        Some(to) => {
            let mut text = letter(topic, &next, to);
            if line.goal.via.as_deref() == Some("pull-repair") {
                text.push_str("\n\n");
                text.push_str(&start_of(next.goal.note.as_deref().unwrap_or_default()));
            }
            Some((to.clone(), text))
        }
        None => closed.then(|| (next.goal.from.clone(), check_letter(topic, &next, &from))),
    };
    let free = match known.filter(|_| !next.goal.state.open()) {
        Some(task) => released(channel, &task.id, clock.now_ms),
        None => vec![],
    };
    // Herder's news about an item waits for other such news (`gather`).
    let reached = RefCell::new(Vec::new());
    let write_about = |to: Vec<String>, tag: Tag, text: &str, new_id: &str, about: Option<About>| {
        let input = PostInput {
            from: &from,
            text,
            kind: Kind::Message,
            tag: Some(tag),
            to: to.clone(),
            reply_to: None,
            paths: vec![],
            ttl_ms: None,
            nonce: None,
            via: line.goal.via.as_deref(),
            verified: false,
        };
        let written = match (decide_post(channel, input, clock.now_ms, clock.at, new_id), about) {
            (Ok(decision), Some(about)) => gather::marked(decision, about),
            (Ok(PostDecision::Append { line, .. }), None) => Some(line),
            // The item matters more than the notice about it.
            _ => None,
        };
        if written.is_some() {
            reached.borrow_mut().extend(to);
        }
        written
    };
    let write = |to: Vec<String>, tag: Tag, text: &str, new_id: &str| {
        write_about(to, tag, text, new_id, None)
    };
    let about = |task: &Task, open: bool| Some(About::of(&task.id, open));
    // An offer says that the item is open; who does it or who closed it, not.
    let offered = asked.is_some() && !doing;
    let post = mail.and_then(|(to, text)| write_about(vec![to], Tag::Important, &text, clock.new_id, about(&next, offered)));
    // Whoever closed the item reads in the answer what it released.
    let starts = free.iter().enumerate().filter_map(|(n, task)| {
        let to = starter(channel, task).filter(|to| *to != from)?;
        let text = format!("{}{}", letter(topic, task, &to), results(channel, task, &next));
        write_about(vec![to], Tag::Important, &text, &format!("{}-{n}", clock.new_id), about(task, true))
    });
    let starts: Vec<String> = starts.collect();
    let owner = owner_ask::mail(channel, topic, (current, &next), &from, &told, clock.now_ms)
        .or_else(|| super::owner_say::mail(topic, current, &next));
    let owner = owner.and_then(|(to, text)| write(to, Tag::Important, &text, &format!("{}-owner", clock.new_id)));
    let open = next.goal.state == GoalState::Open;
    let news = news.and_then(|(to, text)| write_about(to, Tag::Important, &text, &format!("{}-news", clock.new_id), about(&next, open)));
    // The worker is at it already; this can wait until its chat is awake.
    let first = follow::first_follower(topic, current, &next)
        .filter(|(to, _)| !blocked && post.is_none() && *to != from);
    let first = first.and_then(|(to, text)| write_about(vec![to], Tag::Report, &text, &format!("{}-first", clock.new_id), about(&next, false)));
    let asked = asked.filter(|_| post.is_some());
    let written = render_entry(&Entry::Task(line.clone()));
    let released = free.iter().map(|task| task.id.clone()).collect();
    Ok(TaskDecision {
        task: next,
        defaulted_due,
        held_by: None,
        asked,
        released,
        told: if news.is_some() { told } else { vec![] },
        reached: reached.into_inner(),
        // The change comes last: if the write breaks off, the call is repeated
        // and a letter comes twice, but none is lost.
        line: Some(post.into_iter().chain(starts).chain(news).chain(owner).chain(first).chain([written]).collect::<Vec<_>>().join("\n")),
    })
}

#[cfg(test)]
#[path = "task_tests.rs"]
mod tests;
