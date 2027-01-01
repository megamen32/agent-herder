use super::*;

pub(super) fn project_message(message: MessageWire) -> Option<OpenCodeMessage> {
    match message {
        MessageWire::User { id, time, text } => Some(OpenCodeMessage {
            id,
            parent_id: None,
            input_message_ids: None,
            execution_turn_id: None,
            model: None,
            role: "user".into(),
            text,
            created: time.created,
            completed: None,
            partial: None,
            phase: None,
            running_tool: false,
            activity: time.created,
            error: None,
        }),
        MessageWire::Assistant {
            id,
            parent_id,
            input_message_ids,
            execution_turn_id,
            time,
            content,
            model,
            finish,
            error,
        } => {
            let mut activity = time.completed.or(time.streamed).unwrap_or(time.created);
            let mut running_tool = false;
            let mut text = String::new();
            for part in content {
                match part {
                    AssistantContentWire::Text { text: part } => text.push_str(&part),
                    AssistantContentWire::Tool { state, time } => {
                        running_tool |= matches!(state.status.as_str(), "streaming" | "running");
                        if let Some(time) = time {
                            activity = activity.max(time.latest());
                        }
                    }
                    AssistantContentWire::Reasoning { time } => {
                        if let Some(time) = time {
                            activity = activity.max(time.latest());
                        }
                    }
                    AssistantContentWire::Other => {}
                }
            }
            Some(OpenCodeMessage {
                id,
                parent_id,
                input_message_ids,
                execution_turn_id,
                model: model.and_then(SessionModelWire::qualified_id),
                role: "assistant".into(),
                text,
                created: time.created,
                completed: time.completed,
                partial: time.completed.map(|_| false),
                phase: (finish.as_deref() == Some("stop")
                    && !running_tool
                    && error.is_none()
                    && time
                        .completed
                        .is_some_and(|completed| completed >= time.created))
                .then_some("stop"),
                running_tool,
                activity,
                error,
            })
        }
        MessageWire::Other => None,
    }
}

pub(super) fn valid_native_session_id(value: &str) -> bool {
    !value.is_empty()
        && value.starts_with("ses")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

pub(super) fn map_connection_error(error: OpenCodeConnectionError) -> ReadError {
    ReadError(format!("OpenCode native read: {error}"))
}
