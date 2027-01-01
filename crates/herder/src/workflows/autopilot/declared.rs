//! What the executor declared about its own goal in the project topic (`goal_set` with its session):
//! the leader sees it as the model's claim, and the leader's decision goes back to the topic. Pure,
//! except `load` and `record`, which read and append the topic files.
use super::{ChatRecord, tick::Run};
use crate::adapters::chatgpt::{NormalizedMessage, autopilot_loop::OWNER_STOP};
use crate::application::coordination::{
    channel::{Goal, GoalLine, GoalState, Outcome, personal},
    channel_store::ChannelStore,
};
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
    pub topic: Option<&'a str>,
    pub facts: Option<&'a Value>,
}

/// Effect: all declared goals by session. A topic that cannot be read is
/// skipped with a warning; the run keeps any previously attached id.
pub fn load(store: &ChannelStore) -> (BTreeMap<String, Vec<Declared>>, Vec<String>) {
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

/// Pure: keep every goal in a session, so an ongoing run can find its own id.
fn by_session(goals: Vec<Declared>) -> BTreeMap<String, Vec<Declared>> {
    let mut sessions: BTreeMap<String, Vec<Declared>> = BTreeMap::new();
    for declared in goals {
        let Some(session) = declared.goal.session.clone() else { continue };
        sessions.entry(session).or_default().push(declared);
    }
    sessions
}

pub fn for_run<'a>(goals: &'a [Declared], run: Option<&Run>) -> Option<&'a Declared> {
    let Some(shown) = run.and_then(|run| run.declared.as_ref()) else {
        return goals.iter().max_by(|a, b| (&a.goal.since, &a.goal.at).cmp(&(&b.goal.since, &b.goal.at)));
    };
    if let Some(id) = shown["goalId"].as_str() {
        let topic = shown["topic"].as_str()?;
        return goals.iter().find(|row| row.goal.id.as_deref() == Some(id) && row.topic == topic);
    }
    // Old runs have a snapshot but no pin. Never replace that snapshot with
    // the newest goal if the original disappeared or cannot be identified.
    let mut matching = goals.iter().filter(|row| same_claim(shown, &row.goal));
    let found = matching.next()?;
    matching.next().is_none().then_some(found)
}

fn same_claim(shown: &Value, goal: &Goal) -> bool {
    shown["goal"] == json!(goal.text)
        && shown["check"] == json!(goal.check)
        && shown["since"] == json!(goal.since)
}

fn started_ms(goal: &Goal) -> Option<i64> {
    let at = chrono::DateTime::parse_from_rfc3339(goal.since.as_deref().or(goal.at.as_deref())?).ok()?;
    Some(at.timestamp_millis())
}

/// Pure: the claim the leader sees, or None for a goal started before the run's command: that one
/// is about an earlier task. A goal or a command without a time is shown.
fn claim(goal: Option<&Goal>, command_ms: Option<i64>) -> Option<Value> {
    let goal = goal?;
    if let (Some(changed), Some(command)) = (started_ms(goal), command_ms)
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
    let id = run.declared.as_ref().and_then(|seen| seen["goalId"].as_str());
    // An unread topic is not a reason to forget the claim or adopt another goal.
    if (id.is_none() || brief.goal.and_then(|goal| goal.id.as_deref()) == id)
        && let Some(mut value) = claim(brief.goal, run.command_ms)
    {
        value["goalId"] = json!(brief.goal.and_then(|goal| goal.id.as_deref()));
        value["topic"] = json!(brief.topic);
        run.declared = Some(value);
    }
    run.facts = brief.facts.cloned();
}

/// Pure: what the tick decided about the executor's goal. A correction returns a closed or blocked goal
/// to work, an accepted done closes it, an off cancels it. A decision of the leader changes only the goal the
/// leader was shown (`Run::declared` before the tick), not one the agent named during the review.
pub fn verdict_line(before: &ChatRecord, after: &ChatRecord, goal: &Goal) -> Option<GoalLine> {
    let shown = before.runtime.run.as_ref()?.declared.as_ref()?;
    // The same text set again after a close is another goal: `since` tells them apart.
    // for_run already resolved an unpinned legacy claim to a unique goal.
    let id_matches = shown["goalId"].as_str().is_none_or(|id| goal.id.as_deref() == Some(id));
    let reviewed = id_matches && same_claim(shown, goal);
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
pub fn record(store: &ChannelStore, declared: &Declared, line: GoalLine, at: &str) -> std::io::Result<()> {
    let Some(path) = store.topic_path(&declared.topic) else { return Ok(()) };
    let Some(id) = declared.goal.id.as_deref() else { return Ok(()) };
    let line = GoalLine { via: Some("autopilot".into()), at: Some(at.into()), ..line };
    store.transact(&path, |channel| {
        let current = channel.goals.get(&personal::key(id)) == Some(&declared.goal);
        let append = current.then(|| personal::decide(channel, line.clone(), Some(id), None, "").line).flatten();
        Outcome { line: append, result: () }
    })
}

#[cfg(test)]
#[path = "declared_tests.rs"]
mod tests;
