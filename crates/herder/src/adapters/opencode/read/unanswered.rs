//! A prompt that OpenCode admitted and then dropped. Some versions leave no
//! message about a turn they could not start, so the chat would stay silent.
use super::OpenCodeMessage;
use std::collections::BTreeSet;

/// OpenCode starts a turn within this time after it admits the prompt.
const START: f64 = 10_000.0;

/// The prompt that ends this history and is old enough to have been answered.
/// A message of the same millisecond may be its answer, so it counts as one.
pub(super) fn waiting(messages: &[OpenCodeMessage], now_ms: f64) -> Option<&OpenCodeMessage> {
    let prompt = messages.iter().filter(|message| message.role == "user").max_by(|a, b| a.created.total_cmp(&b.created))?;
    let followed = messages.iter().any(|message| message.role != "user" && message.created >= prompt.created);
    (!followed && now_ms - prompt.created >= START).then_some(prompt)
}

/// Whether OpenCode is known to run no turn in `session`. An activity list that
/// could not be read (`None`) proves nothing.
pub(super) fn idle(active: Option<&BTreeSet<String>>, session: &str) -> bool {
    active.is_some_and(|active| !active.contains(session))
}

/// The end of the turn that `prompt` never got, as any failed turn ends.
pub(super) fn failed(prompt: &OpenCodeMessage) -> OpenCodeMessage {
    OpenCodeMessage {
        id: format!("{}_no_answer", prompt.id),
        parent_id: Some(prompt.id.clone()),
        input_message_ids: None,
        execution_turn_id: None,
        model: None,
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
            id: "msg_1".into(), parent_id: None, input_message_ids: None, execution_turn_id: None, model: None, role: "user".into(), text: "hi".into(), created: 5.0, completed: None,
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
            (vec![message("assistant", 5.0), message("user", 5.0)], 9.0 + START, false),
            (vec![message("user", 5.0), message("assistant", 5.0)], 9.0 + START, false),
            (vec![], START, false),
        ] {
            assert_eq!(waiting(&rows, now).is_some(), expected, "{rows:?} {now}");
        }
    }

    #[test]
    fn only_a_read_activity_list_proves_that_nothing_runs() {
        let list = |id: &str| BTreeSet::from([id.to_owned()]);
        assert!(idle(Some(&list("other")), "ses_1") && idle(Some(&BTreeSet::new()), "ses_1"));
        assert!(!idle(Some(&list("ses_1")), "ses_1") && !idle(None, "ses_1"));
    }

    #[test]
    fn the_failure_belongs_to_its_prompt() {
        let failure = failed(&blank());
        assert_eq!((failure.parent_id.as_deref(), failure.role.as_str(), failure.created), (Some("msg_1"), "assistant", 6.0));
        assert!(failure.completed.is_some() && failure.error.is_some());
    }
}
