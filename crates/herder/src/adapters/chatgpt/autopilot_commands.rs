//! Pure command detection over an ordered passive conversation snapshot.
use super::{NormalizedMessage, Role};
use std::collections::HashSet;

#[cfg(test)]
#[path = "autopilot_commands/tests.rs"]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Start(Option<String>),
    /// `/goal <text>`: the run works toward this text; nothing has to guess the goal.
    Goal(String),
    Off,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedCommand {
    pub id: String,
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetectionError {
    BoundaryLost,
}
/// The text after the command word. A line break ends the command word: the task pasted below it is
/// the body of the same message, so the message is still a start.
pub fn command_prefix(text: &str) -> Option<&str> {
    ["/autopilot", "/goal"].iter().find_map(|word| after_word(text, word))
}

fn after_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(word)?;
    if rest.is_empty() || rest.starts_with(' ') || rest.starts_with(['\n', '\r']) {
        Some(rest)
    } else {
        None
    }
}

/// A None cursor means first observation, not an empty previous conversation.
/// Persist the cursor, commands and previous result atomically to make restarts safe.
/// The returned result is from before the first newly detected command.
pub fn detect_commands(
    messages: &[NormalizedMessage],
    cursor: Option<&str>,
    own_ids: &HashSet<String>,
    previous_result: Option<&NormalizedMessage>,
) -> Result<
    (
        Option<String>,
        Vec<DetectedCommand>,
        Option<NormalizedMessage>,
    ),
    DetectionError,
> {
    let start = match cursor {
        None => messages.len(),
        Some("") => 0,
        Some(id) => {
            messages
                .iter()
                .position(|message| message.id == id)
                .ok_or(DetectionError::BoundaryLost)?
                + 1
        }
    };
    let commands: Vec<DetectedCommand> = messages[start..]
        .iter()
        .filter_map(|message| {
            if message.role != Role::User || own_ids.contains(&message.id) {
                return None;
            }
            let text = message.text.trim();
            if let Some(body) = after_word(text, "/goal") {
                let command = match body.trim() {
                    // A bare `/goal` asks to show the goal; it starts nothing.
                    "" => return None,
                    "off" => Command::Off,
                    goal => Command::Goal(goal.into()),
                };
                return Some(DetectedCommand { id: message.id.clone(), command });
            }
            let rest = command_prefix(text)?;
            let command = if rest.is_empty() || rest.starts_with(['\n', '\r']) {
                Command::Start(None)
            } else if rest == " off" {
                Command::Off
            } else if let Some(hint) = rest.strip_prefix(' ') {
                // A task that begins on the command line may go on below it.
                let hint = hint.trim();
                if hint.is_empty() {
                    return None;
                }
                Command::Start(Some(hint.into()))
            } else {
                return None;
            };
            Some(DetectedCommand {
                id: message.id.clone(),
                command,
            })
        })
        .collect();
    let result_end = commands
        .first()
        .and_then(|command| messages.iter().position(|message| message.id == command.id))
        .unwrap_or(messages.len());
    Ok((
        Some(
            messages
                .last()
                .map(|message| message.id.clone())
                .or_else(|| cursor.map(str::to_owned))
                .unwrap_or_default(),
        ),
        commands,
        latest_result(&messages[..result_end]).or_else(|| previous_result.cloned()),
    ))
}

fn is_result(message: &NormalizedMessage) -> bool {
    message.role == Role::Assistant
        && message.end_turn == Some(true)
        && message.completion_status.as_deref() == Some("finished_successfully")
}

pub(super) fn latest_result(messages: &[NormalizedMessage]) -> Option<NormalizedMessage> {
    messages.iter().rev().find(|message| is_result(message)).cloned()
}

/// The first finished answer of `messages`, the answer to a command that opened the chat.
pub fn first_result(messages: &[NormalizedMessage]) -> Option<NormalizedMessage> {
    messages.iter().find(|message| is_result(message)).cloned()
}

/// Pure: the picker label of a model and its thinking effort. Only pairs seen beside the picker (28.12.2026).
/// The thinking model without an effort stands in chats set to Instant: the site itself let the model think.
fn picker_level(model: &str, effort: Option<&str>) -> Option<&'static str> {
    match (model, effort) {
        ("gpt-6-2" | "gpt-6-2-instant", _) => Some("6.2 Sol Instant"),
        ("gpt-6-2-thinking-wm", Some("standard")) => Some("6.2 Sol Medium"),
        ("gpt-6-2-thinking-wm", Some("extended")) => Some("6.2 Sol High"),
        _ => None,
    }
}

/// Pure: the level a person's turn ran on. Its answer may hold many comments before the final message; all of them have
/// to name one model and effort. Ambiguous or unfamiliar evidence stays unset.
pub(crate) fn turn_model(user: &NormalizedMessage, replies: &[NormalizedMessage]) -> Option<&'static str> {
    let answer = replies.iter().rev().find(|reply| is_result(reply))?;
    let model = answer.model.as_deref()?;
    let one = replies.iter().all(|reply| reply.model == answer.model && reply.effort == answer.effort);
    let agrees = user.model.as_deref().is_none_or(|chosen| chosen == model);
    (one && agrees).then(|| picker_level(model, answer.effort.as_deref())).flatten()
}

/// Pure: the task body of a command message, the text after the command word, trimmed. A body on the
/// command line and one on the lines below it are both the task.
pub fn task_body(text: &str) -> Option<&str> {
    command_prefix(text.trim()).map(str::trim).filter(|body| !body.is_empty())
}

fn with_goal_text(mut message: NormalizedMessage) -> NormalizedMessage {
    if message.text.trim().is_empty() {
        message.text = message
            .attachments
            .iter()
            .map(|file| file.name.as_str())
            .filter(|name| !name.trim().is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        if message.text.is_empty() {
            message.text = "[Attachment]".into();
        }
    }
    message
}

/// Pure: the goal of a command that opens the chat. The task body is the goal, with attachments
/// named as the goal when the body is empty. None when the command carries no task.
fn opening_goal(command: &NormalizedMessage) -> Option<NormalizedMessage> {
    let mut goal = command.clone();
    goal.text = task_body(&command.text).unwrap_or_default().to_owned();
    (!goal.text.is_empty() || !goal.attachments.is_empty()).then(|| with_goal_text(goal))
}

#[derive(Clone, Debug, PartialEq)]
pub struct InitialContext {
    /// Full preceding branch for the summarizer; the hint supplements it. A command that opens the
    /// chat with a task gives its task body alone.
    pub preceding: Vec<NormalizedMessage>,
    pub hint: Option<String>,
    pub result: Option<NormalizedMessage>,
    pub goal: Option<NormalizedMessage>,
    pub blocked_reason: Option<String>,
    /// The command has no earlier goal or result and carries its own task: its result is the first
    /// finished answer after it, and until that answer exists the start waits (no block).
    pub opens_chat: bool,
}

/// `previous_result` must be the last saved answer before this command, not its reply.
pub fn initial_context(
    messages: &[NormalizedMessage],
    command_id: &str,
    hint: Option<&str>,
    own_ids: &HashSet<String>,
    previous_result: Option<&NormalizedMessage>,
) -> Result<InitialContext, DetectionError> {
    let end = messages
        .iter()
        .position(|message| message.id == command_id)
        .ok_or(DetectionError::BoundaryLost)?;
    let preceding = &messages[..end];
    let result = latest_result(preceding).or_else(|| previous_result.cloned());
    let goal = preceding
        .iter()
        .rev()
        .find(|message| {
            message.role == Role::User
                && !own_ids.contains(&message.id)
                && (!message.text.trim().is_empty() || !message.attachments.is_empty())
        })
        .cloned()
        .map(with_goal_text);
    // Only the first user message of a chat, with no earlier goal or result, takes its own task body.
    let opens_chat = !preceding.iter().any(|message| message.role == Role::User);
    if let (None, None) = (&goal, &result)
        && opens_chat
        && let Some(task) = opening_goal(&messages[end])
    {
        return Ok(InitialContext {
            preceding: vec![task.clone()],
            hint: hint.map(str::to_owned),
            result: first_result(&messages[end + 1..]),
            goal: Some(task),
            blocked_reason: None,
            opens_chat: true,
        });
    }
    let blocked_reason = match (goal.is_some(), result.is_some()) {
        (false, false) => Some("Missing goal and result".into()),
        (false, true) => Some("Missing goal".into()),
        (true, false) => Some("Missing result".into()),
        (true, true) => None,
    };
    Ok(InitialContext {
        preceding: preceding.to_vec(),
        hint: hint.map(str::to_owned),
        result,
        goal,
        blocked_reason,
        opens_chat: false,
    })
}
