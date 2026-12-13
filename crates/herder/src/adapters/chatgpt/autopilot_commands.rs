//! Pure command detection over an ordered passive conversation snapshot.
use super::{NormalizedMessage, Role};
use std::collections::HashSet;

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

/// A None cursor means first observation, not an empty previous conversation.
/// Persist the returned cursor and commands atomically to make restarts safe.
pub fn detect_commands(
    messages: &[NormalizedMessage],
    cursor: Option<&str>,
    own_ids: &HashSet<String>,
) -> Result<(Option<String>, Vec<DetectedCommand>), DetectionError> {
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
    let commands = messages[start..]
        .iter()
        .filter_map(|message| {
            if message.role != Role::User || own_ids.contains(&message.id) {
                return None;
            }
            let text = message.text.trim();
            let command = if text == "/autopilot" {
                Command::Start(None)
            } else if text == "/autopilot off" {
                Command::Off
            } else if let Some(hint) = text.strip_prefix("/autopilot ") {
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
    Ok((
        Some(
            messages
                .last()
                .map(|message| message.id.clone())
                .or_else(|| cursor.map(str::to_owned))
                .unwrap_or_default(),
        ),
        commands,
    ))
}

#[derive(Clone, Debug, PartialEq)]
pub struct InitialContext {
    /// Full preceding branch for the summarizer; the hint supplements it.
    pub preceding: Vec<NormalizedMessage>,
    pub hint: Option<String>,
    pub result: Option<NormalizedMessage>,
}

/// Saved context must be journaled when a command is first observed.
pub fn initial_context(
    messages: &[NormalizedMessage],
    command_id: &str,
    hint: Option<&str>,
    saved_result: Option<&NormalizedMessage>,
) -> Result<InitialContext, DetectionError> {
    let end = messages
        .iter()
        .position(|message| message.id == command_id)
        .ok_or(DetectionError::BoundaryLost)?;
    let preceding = &messages[..end];
    let result = preceding
        .iter()
        .rev()
        .find(|message| {
            message.role == Role::Assistant
                && message.end_turn == Some(true)
                && message.completion_status.as_deref() == Some("finished_successfully")
        })
        .cloned()
        .or_else(|| saved_result.cloned());
    Ok(InitialContext {
        preceding: preceding.to_vec(),
        hint: hint.map(str::to_owned),
        result,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn message(id: &str, role: Role, text: &str) -> NormalizedMessage {
        NormalizedMessage {
            id: id.into(),
            role,
            text: text.into(),
            attachments: vec![],
            create_time: None,
            model: None,
            phase: None,
            completion_status: None,
            end_turn: None,
        }
    }
    #[test]
    fn detection_handles_first_boundary_receipts_quotes_and_restart() {
        let mut messages = vec![message("old", Role::User, "/autopilot")];
        let (cursor, found) = detect_commands(&messages, None, &HashSet::new()).unwrap();
        assert!(found.is_empty());
        messages.extend([
            message("quote", Role::User, "> /autopilot"),
            message("own", Role::User, "/autopilot"),
            message("start", Role::User, " /autopilot hint "),
            message("reply", Role::Assistant, "/autopilot"),
            message("off", Role::User, "/autopilot off"),
        ]);
        let own = HashSet::from(["own".to_owned()]);
        let (next, commands) = detect_commands(&messages, cursor.as_deref(), &own).unwrap();
        assert_eq!(
            commands,
            vec![
                DetectedCommand {
                    id: "start".into(),
                    command: Command::Start(Some("hint".into()))
                },
                DetectedCommand {
                    id: "off".into(),
                    command: Command::Off
                }
            ]
        );
        assert!(
            detect_commands(&messages, next.as_deref(), &own)
                .unwrap()
                .1
                .is_empty()
        );
        assert_eq!(
            detect_commands(&messages[1..], cursor.as_deref(), &own),
            Err(DetectionError::BoundaryLost)
        );
        let empty = detect_commands(&[], None, &own).unwrap().0;
        assert_eq!(
            detect_commands(
                &[message("new", Role::User, "/autopilot")],
                empty.as_deref(),
                &own
            )
            .unwrap()
            .1
            .len(),
            1
        );
    }
    #[test]
    fn initial_context_excludes_command_reply_and_uses_saved_result() {
        let mut answer = message("answer", Role::Assistant, "result");
        answer.end_turn = Some(true);
        answer.completion_status = Some("finished_successfully".into());
        let messages = vec![
            message("goal", Role::User, "goal"),
            answer.clone(),
            message("cmd", Role::User, "/autopilot"),
            message("reply", Role::Assistant, "reply"),
        ];
        let context = initial_context(&messages, "cmd", Some("hint"), None).unwrap();
        assert_eq!(context.result, Some(answer.clone()));
        assert_eq!(context.preceding.len(), 2);
        assert_eq!(context.hint.as_deref(), Some("hint"));
        assert_eq!(
            initial_context(&messages[2..], "cmd", None, Some(&answer))
                .unwrap()
                .result,
            Some(answer)
        );
        assert_eq!(
            initial_context(&messages, "missing", None, None),
            Err(DetectionError::BoundaryLost)
        );
    }
}
