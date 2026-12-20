//! Pure command detection over an ordered passive conversation snapshot.
use super::{NormalizedMessage, Role};
use std::collections::HashSet;

#[cfg(test)]
#[path = "autopilot_commands/tests.rs"]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Start(Option<String>),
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
pub(super) fn command_prefix(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("/autopilot")?;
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
            let rest = command_prefix(text)?;
            let command = if rest.is_empty() || rest.starts_with(['\n', '\r']) {
                Command::Start(None)
            } else if rest == " off" {
                Command::Off
            } else if let Some(hint) = rest.strip_prefix(' ') {
                let hint = hint.trim();
                if hint.is_empty() || hint.contains('\n') || hint.contains('\r') {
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

pub(super) fn latest_result(messages: &[NormalizedMessage]) -> Option<NormalizedMessage> {
    messages
        .iter()
        .rev()
        .find(|message| {
            message.role == Role::Assistant
                && message.end_turn == Some(true)
                && message.completion_status.as_deref() == Some("finished_successfully")
        })
        .cloned()
}

#[derive(Clone, Debug, PartialEq)]
pub struct InitialContext {
    /// Full preceding branch for the summarizer; the hint supplements it.
    pub preceding: Vec<NormalizedMessage>,
    pub hint: Option<String>,
    pub result: Option<NormalizedMessage>,
    pub goal: Option<NormalizedMessage>,
    pub blocked_reason: Option<String>,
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
        .map(|mut message| {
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
        });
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
    })
}
