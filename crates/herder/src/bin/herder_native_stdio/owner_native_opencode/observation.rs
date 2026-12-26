use super::*;

pub(super) fn opencode_observation(
    messages: Result<OpenCodeSessionMessages, ReadError>,
    turn_id: Option<&str>,
    last_message_id: Option<&str>,
    has_job: bool,
) -> AskObservation {
    let messages = match messages {
        Ok(page) => page.messages,
        Err(error) => {
            return AskObservation {
                read_error: Some(workflow_read_error(error)),
                ..AskObservation::default()
            };
        }
    };
    let user = messages
        .iter()
        .filter(|message| message.role == "user")
        .max_by(|a, b| {
            a.created
                .total_cmp(&b.created)
                .then_with(|| a.id.cmp(&b.id))
        });
    if turn_id.is_some_and(|id| user.is_none_or(|user| user.id != id)) {
        return AskObservation::default();
    }
    let turn = messages
        .iter()
        .filter(|message| user.is_none_or(|user| message.created >= user.created));
    let final_message = turn
        .clone()
        .filter(|message| message.role == "assistant")
        .max_by(|a, b| {
            a.created
                .total_cmp(&b.created)
                .then_with(|| a.id.cmp(&b.id))
        });
    let activity = turn
        .clone()
        .map(|message| message.activity)
        .max_by(f64::total_cmp)
        .map(|time| time.to_string());
    let terminal_turn = !has_job && final_message.is_some_and(|message| {
        message.phase == Some("stop") || (message.completed.is_some() && message.error.is_some())
    }) && !turn.clone().any(|message| message.running_tool);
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
            last_assistant.clone().filter(|text| !text.is_empty()),
        )),
        None => Ok(None),
    };
    AskObservation {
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
