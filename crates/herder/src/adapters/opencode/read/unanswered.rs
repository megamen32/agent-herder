//! A prompt that OpenCode admitted and then dropped. Some versions leave no
//! message about a turn they could not start, so the chat would stay silent.
use super::OpenCodeMessage;

/// OpenCode starts a turn within this time after it admits the prompt.
const START: f64 = 10_000.0;

/// The prompt that ends this history and is old enough to have been answered.
pub(super) fn waiting(messages: &[OpenCodeMessage], now_ms: f64) -> Option<&OpenCodeMessage> {
    let last = messages.iter().max_by(|a, b| a.created.total_cmp(&b.created))?;
    (last.role == "user" && now_ms - last.created >= START).then_some(last)
}

/// The end of the turn that `prompt` never got, as any failed turn ends.
pub(super) fn failed(prompt: &OpenCodeMessage) -> OpenCodeMessage {
    OpenCodeMessage {
        id: format!("{}_no_answer", prompt.id),
        parent_id: Some(prompt.id.clone()),
        role: "assistant".into(),
        text: String::new(),
        // Later than its prompt, so that it is the last message of the history.
        created: prompt.created + 1.0,
        completed: Some(prompt.created + 1.0),
        partial: Some(false),
        phase: None,
        running_tool: false,
        activity: prompt.created,
        error: Some(serde_json::json!({
            "type": "no_answer",
            "message": "OpenCode accepted the prompt and ended without an answer. Check that this model is available there; the server log names the reason.",
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: &str, created: f64) -> OpenCodeMessage {
        OpenCodeMessage { role: role.into(), created, ..failed(&blank()) }
    }

    fn blank() -> OpenCodeMessage {
        OpenCodeMessage {
            id: "msg_1".into(), parent_id: None, role: "user".into(), text: "hi".into(), created: 5.0, completed: None,
            partial: None, phase: None, running_tool: false, activity: 5.0, error: None,
        }
    }

    #[test]
    fn only_an_old_prompt_at_the_end_waits() {
        for (rows, now, expected) in [
            (vec![message("user", 5.0)], 5.0 + START, true),
            (vec![message("user", 5.0)], 4.0 + START, false),
            (vec![message("assistant", 6.0), message("user", 5.0)], 9.0 + START, false),
            (vec![message("assistant", 6.0), message("user", 7.0)], 9.0 + START, true),
            (vec![], START, false),
        ] {
            assert_eq!(waiting(&rows, now).is_some(), expected, "{rows:?} {now}");
        }
    }

    #[test]
    fn the_failure_belongs_to_its_prompt() {
        let failure = failed(&blank());
        assert_eq!((failure.parent_id.as_deref(), failure.role.as_str(), failure.created), (Some("msg_1"), "assistant", 6.0));
        assert!(failure.completed.is_some() && failure.error.is_some());
    }
}
