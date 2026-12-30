//! Goals and to-do lists as lines of a topic file. A member has one goal at a
//! thread; a `goal` line changes only what it names, so an agent can also write
//! one by hand. Lines replace the state, the file keeps the history.

use super::decide::{Code, validate_member};
use super::model::{Channel, Entry, MAX_TEXT_BYTES};
use super::parse::render_entry;
use serde::{Deserialize, Serialize};

pub const MAX_TODOS: usize = 200;
pub const MAX_TODO_BYTES: usize = 2 * 1024;

/// `done` and `blocked` are what the agent says about its own goal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalState {
    #[default]
    Active,
    /// A shared item nobody works on yet.
    Open,
    Blocked,
    #[serde(alias = "completed")]
    Done,
    Cancelled,
}

impl GoalState {
    pub fn open(self) -> bool {
        matches!(self, Self::Open | Self::Active | Self::Blocked)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoState {
    #[default]
    Pending,
    InProgress,
    #[serde(alias = "done")]
    Completed,
    Cancelled,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub text: String,
    #[serde(default)]
    pub state: TodoState,
}

/// One `goal` line: the fields to change. `todos` is always the whole list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalLine {
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<GoalState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todos: Option<Vec<Todo>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// The current goal of one member.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Goal {
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    pub text: String,
    /// How the result is checked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    pub state: GoalState,
    /// Why it is blocked and what was tried, or what proves it is done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub todos: Vec<Todo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// When this goal was set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// When it last changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// Limits shared by tools and hand-written lines.
pub fn check_goal_line(line: &GoalLine) -> Result<(), Code> {
    validate_member(&line.from)?;
    if line.text.as_ref().is_some_and(|t| t.trim().is_empty()) {
        return Err("empty_text");
    }
    let too_long = [&line.text, &line.check, &line.note]
        .into_iter()
        .flatten()
        .any(|t| t.len() > MAX_TEXT_BYTES);
    if too_long {
        return Err("text_too_long");
    }
    let todos = line.todos.as_deref().unwrap_or_default();
    if todos.len() > MAX_TODOS {
        return Err("too_many_todos");
    }
    if todos
        .iter()
        .any(|t| t.text.trim().is_empty() || t.text.len() > MAX_TODO_BYTES)
    {
        return Err("invalid_todo");
    }
    if line
        .session
        .as_ref()
        .is_some_and(|s| s.len() > 256 || s.chars().any(char::is_control))
    {
        return Err("invalid_session");
    }
    if line.thread.as_ref().is_some_and(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err("invalid_goal_thread");
    }
    Ok(())
}

pub fn goal_key(member: &str, thread: Option<&str>) -> String {
    thread.map_or_else(|| member.to_owned(), |thread| format!("{member}\0{thread}"))
}

fn given(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

/// The goal after a line, or `None` when there is no goal to change. Another
/// text starts a new goal, and so does repeating the text of a closed one
/// without naming a state.
pub fn next_goal(current: Option<&Goal>, line: GoalLine) -> Option<Goal> {
    let kept = current.filter(|goal| match &line.text {
        None => true,
        Some(text) => *text == goal.text && (goal.state.open() || line.state.is_some()),
    });
    let Some(goal) = kept else {
        return Some(Goal {
            text: line.text?,
            check: given(line.check),
            state: line.state.unwrap_or_default(),
            note: given(line.note),
            todos: line.todos.unwrap_or_default(),
            session: match line.session {
                None => current.and_then(|goal| goal.session.clone()),
                session => given(session),
            },
            since: line.at.clone(),
            at: line.at,
            from: line.from,
            thread: line.thread,
        });
    };
    let mut goal = goal.clone();
    if let Some(state) = line.state {
        if state != goal.state {
            // The old reason does not explain the new state.
            goal.note = None;
        }
        goal.state = state;
    }
    if line.check.is_some() {
        goal.check = given(line.check);
    }
    if line.note.is_some() {
        goal.note = given(line.note);
    }
    if let Some(todos) = line.todos {
        goal.todos = todos;
    }
    if line.session.is_some() {
        goal.session = given(line.session);
    }
    goal.at = line.at.or(goal.at);
    Some(goal)
}

/// Reopening a personal goal starts another stint; shared items retain
/// their original creation date.
pub(super) fn next_personal_goal(current: Option<&Goal>, line: GoalLine) -> Option<Goal> {
    let mut goal = next_goal(current, line)?;
    if goal.state.open() && current.is_some_and(|old| !old.state.open()) {
        goal.since = goal.at.clone();
    }
    Some(goal)
}

/// Decides a goal change: the goal it leads to and the line to append, if
/// anything changes. A repeated call therefore writes nothing.
pub fn decide_goal(channel: &Channel, line: GoalLine) -> Result<(Goal, Option<String>), Code> {
    check_goal_line(&line)?;
    let current = channel.goals.get(&goal_key(&line.from, line.thread.as_deref()));
    let next = next_personal_goal(current, line.clone()).ok_or("goal_not_set")?;
    let same = current.is_some_and(|goal| {
        *goal
            == Goal {
                at: goal.at.clone(),
                since: goal.since.clone(),
                ..next.clone()
            }
    });
    Ok(match current {
        Some(goal) if same => (goal.clone(), None),
        _ => (next, Some(render_entry(&Entry::Goal(line)))),
    })
}

#[cfg(test)]
#[path = "goal_tests.rs"]
mod tests;
