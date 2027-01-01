//! One journal stream per personal goal. Older herders skip the new entry type;
//! their writes still address the legacy slot, not any of these streams.
use super::decide::{Code, Outcome};
use super::deferred::{parse_due, HOLD_MS};
use super::goal::{Goal, GoalLine, check_goal_line, goal_key, next_personal_goal};
use super::model::{Channel, Entry};
use super::parse::render_entry;
use super::session::canonical;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalLine {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    #[serde(flatten)]
    pub goal: GoalLine,
}

const LEGACY: &str = "legacy:";

pub fn valid(line: &PersonalLine) -> bool {
    line.id.starts_with("g-")
        && line.id.len() <= 80
        && line
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && check_goal_line(&line.goal).is_ok()
}

pub fn key(id: &str) -> String {
    id.strip_prefix(LEGACY)
        .map_or_else(|| format!("\0{id}"), str::to_owned)
}

pub fn legacy(current: Option<&Goal>, line: GoalLine) -> Option<Goal> {
    let mut goal = next_personal_goal(current, line)?;
    goal.id = Some(format!("{LEGACY}{}", goal_key(&goal.from, goal.thread.as_deref())));
    Some(goal)
}

/// A line written by hand names only its member. Without a slot of its own it
/// means that member's one open goal; between several nothing is guessed.
pub fn by_hand(goals: &BTreeMap<String, Goal>, line: GoalLine) -> Option<(String, Goal)> {
    let slot = goal_key(&line.from, line.thread.as_deref());
    if line.thread.is_none() && !goals.contains_key(&slot) && line.text.is_none() {
        let mut open = goals
            .iter()
            .filter(|(_, goal)| goal.from == line.from && goal.state.open());
        if let (Some((key, known)), None) = (open.next(), open.next()) {
            let mut goal = next_personal_goal(Some(known), line)?;
            goal.id = known.id.clone();
            goal.mark = known.mark.clone();
            return Some((key.clone(), goal));
        }
        return None;
    }
    legacy(goals.get(&slot), line).map(|goal| (slot, goal))
}

pub fn next(current: Option<&Goal>, mut line: PersonalLine) -> Option<Goal> {
    // An explicit update may edit the wording without disturbing the rest of the goal.
    let text = if current.is_some() {
        line.goal.text.take()
    } else {
        None
    };
    let mut goal = next_personal_goal(current, line.goal)?;
    if let Some(text) = text {
        goal.text = text;
    }
    goal.id = Some(line.id);
    // Keep the creating thread's mark even when the goal is updated by id.
    goal.mark = current.map_or(line.mark, |known| known.mark.clone());
    Some(goal)
}

pub fn silent(goal: &Goal, now_ms: i64) -> bool {
    goal.state.open()
        && goal
            .at
            .as_deref()
            .and_then(parse_due)
            .is_some_and(|at| now_ms.saturating_sub(at) >= HOLD_MS)
}

fn same_thread(goal: &Goal, session: Option<&str>, mark: Option<&str>) -> bool {
    if let (Some(a), Some(b)) = (goal.mark.as_deref(), mark) {
        return a == b;
    }
    match (goal.session.as_deref(), session) {
        (Some(a), Some(b)) => canonical(a) == b,
        _ => false,
    }
}

fn one<'a>(mut goals: impl Iterator<Item = &'a Goal>) -> Option<&'a Goal> {
    let goal = goals.next()?;
    goals.next().is_none().then_some(goal)
}

#[derive(Debug)]
pub enum Refusal {
    Code(Code),
    Ambiguous(Vec<Goal>),
}

pub struct Saved {
    pub goal: Goal,
    pub others: Vec<Goal>,
}

/// Resolve and write under the same topic lock. A command with no safe target
/// returns the alternatives without writing an event.
pub fn decide(
    channel: &Channel,
    mut line: GoalLine,
    id: Option<&str>,
    mark: Option<&str>,
    new_id: &str,
) -> Outcome<Result<Saved, Refusal>> {
    let refused = |why| Outcome {
        line: None,
        result: Err(why),
    };
    let code = |why| refused(Refusal::Code(why));
    if let Err(why) = check_goal_line(&line) {
        return code(why);
    }
    let active: Vec<&Goal> = channel
        .goals
        .values()
        .filter(|goal| goal.from == line.from && goal.state.open())
        .collect();
    let thread = |goal: &&Goal| same_thread(goal, line.session.as_deref(), mark);
    let known = if let Some(id) = id {
        match channel
            .goals
            .get(&key(id))
            .filter(|goal| goal.from == line.from && goal.id.as_deref() == Some(id))
        {
            Some(goal) => Some(goal),
            None => return code("goal_not_found"),
        }
    } else if let Some(text) = &line.text {
        let repeats = |goal: &&Goal| {
            &goal.text == text
                && (thread(goal)
                    || (mark.is_none()
                        && line.session.is_none()
                        && goal.mark.is_none()
                        && goal.session.is_none()))
        };
        let mut open = active.iter().copied().filter(repeats).peekable();
        if open.peek().is_some() {
            one(open)
        } else {
            // A retry after completion stays addressed to that goal. The old
            // hand-written slot retains its original reopen-by-text behavior.
            one(channel
                .goals
                .values()
                .filter(|goal| goal.from == line.from && !goal.state.open())
                .filter(repeats))
        }
    } else {
        match active.as_slice() {
            [] => return code("goal_not_set"),
            [goal] => Some(*goal),
            _ => match one(active.iter().copied().filter(thread)) {
                Some(goal) => Some(goal),
                None => return refused(Refusal::Ambiguous(active.into_iter().cloned().collect())),
            },
        }
    };
    // Session attribution belongs to the selected goal, not to an updater
    // using the one-goal fallback or an explicit id.
    if let Some(known) = known {
        let learns_session =
            known.session.is_none() && same_thread(known, line.session.as_deref(), mark);
        if !learns_session {
            line.session = None;
        }
    } else if line.session.is_none() && let Some(mark) = mark {
        // A newly declared goal may take the caller's known session, not
        // another member slot's. Conflicting addresses are left unlinked.
        let mut linked = channel.goals.values()
            .filter(|goal| goal.from == line.from && goal.mark.as_deref() == Some(mark))
            .filter_map(|goal| goal.session.as_deref().map(canonical));
        if let Some(session) = linked.next()
            && linked.all(|other| other == session)
        {
            line.session = Some(session);
        }
    }
    let allocated = || {
        let suffix: String = new_id
            .strip_prefix("m-")
            .unwrap_or(new_id)
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() || ch == '-' { ch } else { '-' })
            .collect();
        let stem = format!("g-{suffix}");
        if !channel.goals.contains_key(&key(&stem)) {
            return stem;
        }
        // A collision never overwrites a goal, including closed ones.
        (2..)
            .map(|n| format!("{stem}-{n}"))
            .find(|id| !channel.goals.contains_key(&key(id)))
            .expect("finite journal")
    };
    let id = known
        .and_then(|goal| goal.id.clone())
        .unwrap_or_else(allocated);
    let (goal, entry) = if id.starts_with(LEGACY) {
        line.thread = known.and_then(|goal| goal.thread.clone());
        (legacy(known, line.clone()), Entry::Goal(line))
    } else {
        let event = PersonalLine {
            id,
            mark: mark.map(str::to_owned),
            goal: line,
        };
        if !valid(&event) {
            return code("invalid_goal_id");
        }
        (next(known, event.clone()), Entry::PersonalGoal(event))
    };
    let Some(goal) = goal else {
        return code("goal_not_set");
    };
    let unchanged = known.is_some_and(|before| {
        *before
            == Goal {
                at: before.at.clone(),
                ..goal.clone()
            }
    });
    let line = (!unchanged).then(|| render_entry(&entry));
    let others = active
        .into_iter()
        .filter(|other| other.id != goal.id)
        .cloned()
        .collect();
    Outcome {
        line,
        result: Ok(Saved {
            goal: if unchanged {
                known.unwrap().clone()
            } else {
                goal
            },
            others,
        }),
    }
}
