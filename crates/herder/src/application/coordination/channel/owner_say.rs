//! The owner's own word to a branch of the plan («Сказать своё» on the board):
//! change the goal, it matters more, stop this. It is written as the owner's
//! words, the branch needs a decision at once, and its lead (else the project's
//! coordinator) gets the words marked as the owner's. Only a call with
//! `me: "owner"` may say it, and only to a branch, so an agent cannot slip its
//! own words into an ordinary item as the owner's.

use super::address::COORDINATOR;
use super::decide::Code;
use super::goal::GoalLine;
use super::model::Channel;
use super::task::{Task, TaskLine};

/// The only caller whose words are the owner's.
pub const OWNER: &str = "owner";
/// A word, not a report.
pub const MAX_SAY_BYTES: usize = 2048;

/// The line with the owner's word checked and written as the note.
pub(super) fn said(channel: &Channel, current: Option<&Task>, line: TaskLine) -> Result<TaskLine, Code> {
    let Some(words) = line.owner_said.as_deref().map(str::trim) else { return Ok(line) };
    if words.is_empty() || words.len() > MAX_SAY_BYTES {
        return Err("invalid_say");
    }
    if line.goal.from.trim() != OWNER {
        return Err("say_owner_only");
    }
    let branch = current.is_some_and(|task| super::tree::branch(channel, task));
    if !branch {
        return Err("say_branch_only");
    }
    let words = words.to_owned();
    Ok(TaskLine {
        goal: GoalLine { note: Some(format!("The owner's own words: {words}")), ..line.goal },
        owner_said: Some(words),
        ..line
    })
}

/// The words after a line: new words of the owner, or none once somebody
/// writes the decision as the note.
pub(super) fn next(current: Option<&Task>, line: &TaskLine) -> Option<String> {
    match (&line.owner_said, &line.goal.note) {
        (Some(words), _) => Some(words.clone()),
        (None, Some(_)) => None,
        (None, None) => current.and_then(|task| task.owner_said.clone()),
    }
}

/// The letter that brings new words of the owner to whoever decides on the branch.
pub(super) fn mail(topic: &str, before: Option<&Task>, after: &Task) -> Option<(Vec<String>, String)> {
    let words = after.owner_said.as_deref()?;
    if before.and_then(|task| task.owner_said.as_deref()) == Some(words) {
        return None;
    }
    let to = after.lead.as_deref().map(str::trim).filter(|lead| !lead.is_empty()).unwrap_or(COORDINATOR);
    let id = &after.id;
    let text = format!(
        "The owner's own words about the branch \"{id}\" ({title}) in the shared list \"{topic}\":\n«{words}»\n\nThese are the owner's words, not an agent's. Decide on the branch now: change its goal or way, its order, or stop it, as the words say. Write the decision as its note: goal_set {{\"topic\":\"{topic}\",\"me\":\"{to}\",\"id\":\"{id}\",\"note\":\"what you decided\"}}.",
        title = after.goal.text.lines().next().unwrap_or_default().trim(),
    );
    Some((vec![to.to_owned()], text))
}

#[cfg(test)]
#[path = "owner_say_tests.rs"]
mod tests;
