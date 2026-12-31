use super::*;

/// An assistant row ends its turn when it stopped, or when it completed with a provider error.
fn finished_row(message: &OpenCodeMessage) -> bool {
    (message.phase == Some("stop") && message.partial != Some(true))
        || (message.completed.is_some() && message.error.is_some())
}

pub(super) fn opencode_observation(
    messages: Result<OpenCodeSessionMessages, ReadError>,
    turn_id: Option<&str>,
    last_message_id: Option<&str>,
    has_job: bool,
) -> AskObservation {
    let mut messages = match messages {
        Ok(page) => page.messages,
        Err(error) => {
            return AskObservation {
                read_error: Some(workflow_read_error(error)),
                ..AskObservation::default()
            };
        }
    };
    messages.sort_by(|a, b| a.created.total_cmp(&b.created).then_with(|| a.id.cmp(&b.id)));
    let start = match turn_id {
        Some(id) => {
            let Some(index) = messages.iter().position(|row| row.role == "user" && row.id == id) else {
                return AskObservation::default();
            };
            index
        }
        None => messages.iter().rposition(|row| row.role == "user").unwrap_or(0),
    };
    let rows = &messages[start..];
    let len = herder::workflows::opencode_turn_len(rows.iter().skip(1).map(|row| (
        row.role == "user", row.role == "assistant" && finished_row(row),
    )));
    let turn = rows.iter().take(1 + len);
    let final_message = turn.clone().rfind(|message| message.role == "assistant");
    let activity = turn
        .clone()
        .map(|message| message.activity)
        .max_by(f64::total_cmp)
        .map(|time| time.to_string());
    let terminal_turn = !has_job && final_message.is_some_and(finished_row)
        && !turn.clone().any(|message| message.running_tool);
    let last_assistant = final_message
        .filter(|_| terminal_turn)
        .map(|message| message.text.trim().to_owned());
    let outcome = match final_message.filter(|_| terminal_turn) {
        Some(message) if message.error.is_some() => {
            let error =
                herder::application::provider_failure::describe(message.error.as_ref().unwrap());
            Err(format!("OpenCode turn reported an error: {error}"))
        }
        Some(message) => Ok(take_unseen_completion(
            last_message_id,
            &message.id,
            last_assistant.clone(),
        )),
        None => Ok(None),
    };
    let opencode_answer_model = match (turn_id, &outcome, final_message) {
        (Some(_), Ok(Some(_)), Some(message)) => message.model.as_ref().zip(message.completed)
            .map(|(model, completed)| herder::workflows::OpenCodeAnswerModel {
                model: model.clone(),
                completed_ms: completed as u64,
            }),
        _ => None,
    };
    AskObservation {
        opencode_answer_model,
        native_question: None,
        activity,
        last_assistant,
        terminal_turn,
        outcome,
        read_error: None,
    }
}

pub(super) fn bounded_status(
    needs_permission: bool,
    archived: bool,
    running: bool,
    outcome: Option<&str>,
) -> &'static str {
    if needs_permission {
        "needs_input"
    } else if archived {
        "stopped"
    } else if running {
        "running"
    } else if outcome
        .is_some_and(|value| matches!(value, "failed" | "error" | "cancelled" | "interrupted"))
    {
        "failed"
    } else {
        "idle"
    }
}
