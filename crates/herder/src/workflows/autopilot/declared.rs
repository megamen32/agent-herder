//! What the executor declared about its own goal in the project topic (`goal_set` with its session):
//! the leader sees it as the model's claim, and the leader's decision goes back to the topic. Pure,
//! except `load` and `record`, which read and append the topic files.
use super::{ChatRecord, tick::Run};
use crate::adapters::chatgpt::{NormalizedMessage, autopilot_loop::OWNER_STOP};
use crate::application::coordination::channel::{Goal, GoalLine, GoalState};
#[cfg(unix)]
use crate::application::coordination::{channel::{Outcome, decide_goal}, channel_store::ChannelStore};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Characters of a returned correction kept as the note of the reopened goal.
const NOTE_CHARS: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    pub topic: String,
    pub goal: Goal,
}

/// What a tick knows about the executor's claims: the declared goal and the facts herder collected.
#[derive(Clone, Copy, Debug, Default)]
pub struct Brief<'a> {
    pub goal: Option<&'a Goal>,
    pub facts: Option<&'a Value>,
}

/// A supplied channel authority can load and append declared-goal decisions.
/// No implementation is supplied for an unavailable native store.
pub trait DeclaredStore: Send + Sync {
    fn load_goals(&self) -> (BTreeMap<String, Declared>, Vec<String>);
    fn record_goal(&self, declared: &Declared, line: GoalLine, at: &str) -> std::io::Result<()>;
}

#[cfg(unix)]
impl DeclaredStore for ChannelStore {
    fn load_goals(&self) -> (BTreeMap<String, Declared>, Vec<String>) { load(self) }
    fn record_goal(&self, declared: &Declared, line: GoalLine, at: &str) -> std::io::Result<()> {
        record(self, declared, line, at)
    }
}

/// Effect: the declared goal of every session, the latest one when a session has several. A topic that
/// cannot be read is skipped with a warning: the run goes on without the claim.
#[cfg(unix)]
pub fn load(store: &ChannelStore) -> (BTreeMap<String, Declared>, Vec<String>) {
    let mut found = Vec::new();
    let mut warnings = Vec::new();
    match store.topics() {
        Ok(topics) => {
            for topic in topics {
                match store.topic_path(&topic).map(|path| store.read(&path)) {
                    Some(Ok(channel)) => found.extend(channel.goals.into_values().map(|goal| Declared { topic: topic.clone(), goal })),
                    Some(Err(error)) => warnings.push(format!("autopilot goals: topic {topic}: {error}")),
                    None => {}
                }
            }
        }
        Err(error) => warnings.push(format!("autopilot goals: {error}")),
    }
    (by_session(found), warnings)
}

/// Pure: the goals by their session; of several goals of one session the one changed last.
fn by_session(goals: Vec<Declared>) -> BTreeMap<String, Declared> {
    let mut sessions: BTreeMap<String, Declared> = BTreeMap::new();
    for declared in goals {
        let Some(session) = declared.goal.session.clone() else { continue };
        if sessions.get(&session).is_none_or(|known| known.goal.at < declared.goal.at) {
            sessions.insert(session, declared);
        }
    }
    sessions
}

fn changed_ms(goal: &Goal) -> Option<i64> {
    let at = chrono::DateTime::parse_from_rfc3339(goal.at.as_deref()?).ok()?;
    Some(at.timestamp_millis())
}

/// Pure: the claim the leader sees, or None for a goal last changed before the run's command: that one
/// is about an earlier task. A goal or a command without a time is shown.
fn claim(goal: Option<&Goal>, command_ms: Option<i64>) -> Option<Value> {
    let goal = goal?;
    if let (Some(changed), Some(command)) = (changed_ms(goal), command_ms)
        && changed < command
    {
        return None;
    }
    Some(json!({"goal": goal.text, "check": goal.check, "since": goal.since, "state": goal.state, "note": goal.note, "todos": goal.todos}))
}

/// Pure: whether the claim the leader reviewed says the work is over.
pub fn claims_end(run: &Run) -> bool {
    run.declared.as_ref().is_some_and(|claim| claim["state"] == "done" || claim["state"] == "blocked")
}

/// The run's claim and facts from the last read. The time of the command is kept: a later window may start after it.
pub fn refresh(run: &mut Run, brief: Option<Brief>, messages: &[NormalizedMessage], command_id: &str) {
    let seconds = messages.iter().find(|m| m.id == command_id).and_then(|m| m.create_time);
    run.command_ms = run.command_ms.or(seconds.map(|seconds| (seconds * 1000.0) as i64));
    let brief = brief.unwrap_or_default();
    run.declared = claim(brief.goal, run.command_ms);
    run.facts = brief.facts.cloned();
}

/// Pure: what the tick decided about the executor's goal. A correction returns a closed or blocked goal
/// to work, an accepted done closes it, an off cancels it. A decision of the leader changes only the goal the
/// leader was shown (`Run::declared` before the tick), not one the agent named during the review.
pub fn verdict_line(before: &ChatRecord, after: &ChatRecord, goal: &Goal) -> Option<GoalLine> {
    let shown = before.runtime.run.as_ref()?.declared.as_ref()?;
    // The same text set again after a close is another goal: `since` tells them apart.
    let reviewed = shown["goal"] == json!(goal.text) && shown["check"] == json!(goal.check) && shown["since"] == json!(goal.since);
    let count = |record: &ChatRecord| record.runtime.run.as_ref().map_or(0, |run: &Run| run.state.corrections.len());
    let (state, note) = if after.runtime.run.is_none() {
        let stop = after.last_stop.as_ref().filter(|stop| Some(*stop) != before.last_stop.as_ref())?;
        match stop.reason.as_str() {
            "done" if reviewed => (GoalState::Done, "Лидер автопилота принял результат".to_owned()),
            OWNER_STOP => (GoalState::Cancelled, "Остановлено владельцем".to_owned()),
            "disabled by human" => (GoalState::Cancelled, "Остановлено человеком".to_owned()),
            _ => return None,
        }
    } else if reviewed && count(after) > count(before) {
        let text = &after.runtime.run.as_ref()?.state.corrections.last()?.text;
        (GoalState::Active, format!("Лидер автопилота вернул работу: {}", text.chars().take(NOTE_CHARS).collect::<String>()))
    } else {
        return None;
    };
    (state != goal.state).then(|| GoalLine {
        from: goal.from.clone(),
        state: Some(state),
        note: Some(note),
        ..GoalLine::default()
    })
}

/// Effect: appends the line, unless the agent changed its goal in the meantime.
#[cfg(unix)]
pub fn record(store: &ChannelStore, declared: &Declared, line: GoalLine, at: &str) -> std::io::Result<()> {
    let Some(path) = store.topic_path(&declared.topic) else { return Ok(()) };
    let line = GoalLine { via: Some("autopilot".into()), at: Some(at.into()), ..line };
    store.transact(&path, |channel| {
        let current = channel.goals.get(&declared.goal.from) == Some(&declared.goal);
        let decided = current.then(|| decide_goal(channel, line.clone()).ok()).flatten();
        Outcome { line: decided.and_then(|(_, line)| line), result: () }
    })
}

#[cfg(test)]
#[path = "declared_tests.rs"]
mod tests;
