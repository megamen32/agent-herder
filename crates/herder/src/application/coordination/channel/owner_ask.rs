//! What a shared item waits for from the owner. The owner sees only a question
//! in plain words with its options and answers it in the progress window. The
//! project's coordinator hears of it first: it settles what it can, and passes
//! the rest on once, with a notification. A mark without a question is the
//! coordinator's to sort out.

use super::address::COORDINATOR;
use super::attend::coordinator;
use super::decide::Code;
use super::goal::{GoalLine, GoalState};
use super::model::Channel;
use super::task::{Task, TaskLine, start_of};
use serde::{Deserialize, Serialize};

pub(super) const MAX_OPTIONS: usize = 6;
const MAX_QUESTION_BYTES: usize = 2048;
const MAX_OPTION_BYTES: usize = 240;
/// Hears of a project that has no coordinator of its own.
const FALLBACK: &str = "coordinator@agent-herder";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerAsk {
    pub text: String,
    #[serde(default, deserialize_with = "none_is_empty", skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// Who asks, and so who is woken by the answer; herder fills it in.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
}

/// What the owner said, and to which question: an old window must not answer a new one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Choice {
    pub answer: String,
    #[serde(default)]
    pub question: Option<String>,
}

fn none_is_empty<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Vec<String>, D::Error> {
    Option::deserialize(input).map(Option::unwrap_or_default)
}

pub(super) fn check_ask(ask: &OwnerAsk) -> Result<(), Code> {
    let fits = |text: &str, max: usize| !text.trim().is_empty() && text.len() <= max;
    let fine = fits(&ask.text, MAX_QUESTION_BYTES)
        && ask.options.len() <= MAX_OPTIONS
        && ask.options.iter().all(|option| fits(option, MAX_OPTION_BYTES));
    if fine { Ok(()) } else { Err("invalid_question") }
}

/// An answer that nothing waits for: the second press of a button, or the
/// question has changed since.
pub(super) fn too_late(current: Option<&Task>, line: &TaskLine) -> bool {
    let Some((choice, task)) = line.choice.as_ref().zip(current) else { return false };
    let asked = task.question.as_ref().map(|ask| ask.text.as_str());
    !task.needs_owner || choice.question.as_deref().is_some_and(|said| Some(said) != asked)
}

/// The line as it is written: a question marks the item, and an answer becomes
/// its note, takes the mark away and lets a stuck item move on. An item with a
/// size is handed out again, any other stays with whoever had it.
pub(super) fn settled(current: Option<&Task>, line: TaskLine) -> TaskLine {
    let line = match line.question {
        Some(ask) => TaskLine { needs_owner: Some(true), question: Some(OwnerAsk { by: line.goal.from.clone(), ..ask }), ..line },
        None => line,
    };
    let Some((choice, task)) = line.choice.clone().zip(current) else { return line };
    let stuck = task.goal.state == GoalState::Blocked;
    let asked = task.question.as_ref().map_or(String::new(), |ask| format!(" (asked: {})", ask.text));
    TaskLine {
        choice: None,
        needs_owner: Some(false),
        assignee: stuck.then(|| task.assignee.clone().filter(|_| task.size.is_none()).unwrap_or_default()),
        goal: GoalLine {
            state: stuck.then_some(GoalState::Open),
            note: Some(format!("The owner's answer: {}{asked}", choice.answer.trim())),
            ..line.goal
        },
        ..line
    }
}

/// The question of an item after a line; it goes with the mark.
pub(super) fn question(current: Option<&Task>, asked: Option<OwnerAsk>, waits: bool) -> Option<OwnerAsk> {
    asked.or_else(|| current.and_then(|task| task.question.clone())).filter(|_| waits)
}

fn to_coordinator(topic: &str, task: &Task, to: &str) -> String {
    let id = &task.id;
    let settle = format!(
        "What the owner's rules already answer, settle yourself: goal_set {{\"topic\":\"{topic}\",\"me\":\"{to}\",\"id\":\"{id}\",\"needsOwner\":false,\"note\":\"what to do\"}}; it wakes whoever waits."
    );
    let Some(ask) = &task.question else {
        let note = task.goal.note.as_ref().map_or(String::new(), |note| format!("\nNote: {}", start_of(note)));
        return format!(
            "\"{id}\" in the shared list \"{topic}\" is marked as waiting for the owner, but it has no question, so the owner is not asked.\n{}{note}\n\n{settle} Only the owner can decide: add question {{\"text\":\"…\",\"options\":[…]}} in plain Russian and tell them.",
            start_of(&task.goal.text),
        );
    };
    let options = if ask.options.is_empty() { String::new() } else { format!("\nOptions: {}", ask.options.join(" | ")) };
    format!(
        "{} asks the owner about \"{id}\" in the shared list \"{topic}\".\nQuestion: {}{options}\n\n{settle} Otherwise tell the owner once, with a notification on the phone: this question and its options. They answer in the progress window (progress_show) or to you; then pass their own words on: goal_set {{\"topic\":\"{topic}\",\"me\":\"{to}\",\"id\":\"{id}\",\"choice\":{{\"answer\":\"…\"}}}}.",
        ask.by, ask.text,
    )
}

/// The letter about an item that began to wait for the owner, or asks something new.
fn begins(channel: &Channel, topic: &str, before: Option<&Task>, after: &Task, by: &str, now_ms: i64) -> Option<(Vec<String>, String)> {
    let words = |task: &Task| task.question.as_ref().map(|ask| (ask.text.clone(), ask.options.clone()));
    let known = before.is_some_and(|task| task.needs_owner && words(task) == words(after));
    if !after.needs_owner || known {
        return None;
    }
    let holder = coordinator(channel, now_ms);
    // The coordinator that asks knows of it already.
    if holder.as_deref() == Some(by) {
        return None;
    }
    let to = holder.as_ref().map_or(FALLBACK, |_| COORDINATOR);
    Some((vec![to.into()], to_coordinator(topic, after, holder.as_deref().unwrap_or(COORDINATOR))))
}

/// The letter about an answer, to whoever asked and whoever works on the item.
fn ends(topic: &str, before: Option<&Task>, after: &Task, by: &str, told: &[String]) -> Option<(Vec<String>, String)> {
    let before = before.filter(|task| task.needs_owner && !after.needs_owner && after.goal.state.open())?;
    let asked = before.question.as_ref();
    let asker = asked.map_or(before.goal.from.clone(), |ask| ask.by.clone());
    let mut to = vec![asker];
    to.extend(before.assignee.clone().filter(|who| !to.contains(who)));
    to.retain(|who| who != by && !told.contains(who));
    let question = asked.map_or(String::new(), |ask| format!("\nYou asked: {}", ask.text));
    let note = after.goal.note.as_deref().map_or(String::new(), |note| format!("\n{}", start_of(note)));
    (!to.is_empty()).then(|| {
        (to, format!("\"{}\" in the shared list \"{topic}\" no longer waits for the owner.{question}{note}\n\nGo on with it.", after.id))
    })
}

/// The letter a change of an item causes because of the owner, if any.
pub(super) fn mail(
    channel: &Channel,
    topic: &str,
    (before, after): (Option<&Task>, &Task),
    by: &str,
    told: &[String],
    now_ms: i64,
) -> Option<(Vec<String>, String)> {
    begins(channel, topic, before, after, by, now_ms).or_else(|| ends(topic, before, after, by, told))
}

/// What the answer to a caller adds while the item waits for the owner.
pub fn owner_hint(task: &Task) -> Option<String> {
    let missing = task.needs_owner && task.question.is_none();
    missing.then(|| "The owner is not asked yet: only the coordinator hears of it. Pass question {text, options} in plain Russian, so that the owner can answer with one press.".into())
}

#[cfg(test)]
#[path = "owner_ask_tests.rs"]
mod tests;
