//! Read and project the same turn evidence for AHAP and the legacy HTTP owner.
use super::*;
use crate::workflows::{
    opencode_answer_matches_prompt, opencode_prompt_id, opencode_turn_len, take_unseen_completion,
    workflow_read_error,
    AskObservation, NativeQuestion,
};

pub struct WorkflowTurnEvidence {
    pub messages: Result<OpenCodeSessionMessages, ReadError>,
    prompt_id: Option<String>,
    has_job: bool,
    question: Option<NativeQuestion>,
}

impl WorkflowTurnEvidence {
    pub fn observation(self, last_message_id: Option<&str>) -> AskObservation {
        let mut observed = opencode_observation(
            self.messages,
            self.prompt_id.as_deref(),
            last_message_id,
            self.has_job,
        );
        if !observed.terminal_turn && observed.read_error.is_none() {
            observed.native_question = self.question;
        }
        observed
    }
}

impl OpenCodeSessionReader {
    pub async fn read_workflow_evidence(
        &self,
        target: &SessionAddress,
        turn_id: Option<&str>,
    ) -> WorkflowTurnEvidence {
        let prompt_id = turn_id.map(opencode_prompt_id);
        let has_job = self.has_job(&target.native_session_id).await;
        let messages = self
            .workflow_messages_through(target, prompt_id.as_deref())
            .await;
        let question = match (&messages, &prompt_id) {
            (Ok(page), Some(prompt)) => match question_message(&page.messages, prompt) {
                Some(message) => self.pending_workflow_question(target, message).await,
                None => None,
            },
            _ => None,
        };
        WorkflowTurnEvidence {
            messages,
            prompt_id,
            has_job,
            question,
        }
    }
}

/// Read a form only for an unambiguous active assistant row of the exact turn.
fn question_message<'a>(messages: &'a [OpenCodeMessage], prompt: &str) -> Option<&'a str> {
    let mut candidates = messages.iter().filter(|row| {
        row.role == "assistant" && row.running_tool && row.parent_id.as_deref() == Some(prompt)
    });
    let message = candidates.next()?;
    candidates.next().is_none().then_some(message.id.as_str())
}

/// An assistant row ends its turn when it stopped, or when it completed with a provider error.
fn finished_row(message: &OpenCodeMessage) -> bool {
    (message.phase == Some("stop") && message.partial != Some(true))
        || (message.completed.is_some() && message.error.is_some())
}

pub fn opencode_observation(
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
    messages.sort_by(|a, b| {
        a.created
            .total_cmp(&b.created)
            .then_with(|| a.id.cmp(&b.id))
    });
    let start = match turn_id {
        Some(id) => {
            let Some(index) = messages
                .iter()
                .position(|row| row.role == "user" && row.id == id)
            else {
                return AskObservation::default();
            };
            index
        }
        None => messages
            .iter()
            .rposition(|row| row.role == "user")
            .unwrap_or(0),
    };
    let rows = &messages[start..];
    let len = opencode_turn_len(rows.iter().skip(1).map(|row| {
        (
            row.role == "user",
            row.role == "assistant" && finished_row(row),
        )
    }));
    let turn = rows.iter().take(1 + len);
    let final_message = turn.clone().rfind(|message| message.role == "assistant");
    let activity = turn
        .clone()
        .map(|message| message.activity)
        .max_by(f64::total_cmp)
        .map(|time| time.to_string());
    let parent = final_message.and_then(|message| message.parent_id.as_deref());
    let terminal_turn = opencode_answer_matches_prompt(turn_id, parent)
        && !has_job
        && final_message.is_some_and(finished_row)
        && !turn.clone().any(|message| message.running_tool);
    let last_assistant = final_message
        .filter(|_| terminal_turn)
        .map(|message| message.text.trim().to_owned());
    let outcome = match final_message.filter(|_| terminal_turn) {
        Some(message) if message.error.is_some() => {
            let error =
                crate::application::provider_failure::describe(message.error.as_ref().unwrap());
            Err(format!("OpenCode turn reported an error: {error}"))
        }
        Some(message) => Ok(take_unseen_completion(
            last_message_id,
            &message.id,
            last_assistant.clone(),
        )),
        None => Ok(None),
    };
    AskObservation {
        opencode_answer_model: None,
        native_question: None,
        activity,
        last_assistant,
        terminal_turn,
        outcome,
        read_error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::WorkflowReadError;

    #[test]
    fn only_a_unique_active_assistant_of_the_bound_prompt_can_have_a_form() {
        let row = |id: &str, role: &str, parent: &str, running_tool| OpenCodeMessage {
            id: id.into(),
            parent_id: Some(parent.into()),
            input_message_ids: None,
            execution_turn_id: None,
            model: None,
            role: role.into(),
            text: String::new(),
            created: 0.0,
            completed: None,
            partial: None,
            phase: None,
            running_tool,
            activity: 0.0,
            error: None,
        };
        let matching = row("matched", "assistant", "prompt", true);
        let other = row("other", "assistant", "other-prompt", true);
        let idle = row("idle", "assistant", "prompt", false);
        let user = row("user", "user", "prompt", true);
        for (rows, expected) in [
            (vec![other.clone(), idle, user], None),
            (vec![other, matching.clone()], Some("matched")),
            (vec![matching.clone(), matching], None),
        ] {
            assert_eq!(question_message(&rows, "prompt"), expected);
        }
    }

    #[test]
    fn no_question_is_exported_on_a_failed_read() {
        let observed = WorkflowTurnEvidence {
            messages: Err(ReadError(
                "OpenCode message history returned HTTP 429".into(),
            )),
            prompt_id: Some("prompt".into()),
            has_job: false,
            question: Some(NativeQuestion {
                form_id: "form".into(),
                field_key: "q0".into(),
                message_id: "assistant".into(),
                tool_id: "tool".into(),
                question: crate::workflows::ChildQuestion {
                    question: "?".into(),
                    options: vec![],
                },
            }),
        }
        .observation(None);
        assert!(observed.native_question.is_none());
        assert_eq!(observed.read_error, Some(WorkflowReadError::RateLimited));
    }
}
