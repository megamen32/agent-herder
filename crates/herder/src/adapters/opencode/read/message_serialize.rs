use super::OpenCodeMessage;
use serde::{Serialize, Serializer, ser::SerializeStruct};

impl Serialize for OpenCodeMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let fields = 7
            + usize::from(self.model.is_some())
            + usize::from(self.input_message_ids.is_some())
            + usize::from(self.execution_turn_id.is_some())
            + usize::from(self.phase.is_some());
        let writes_failure = self.role == "assistant"
            && !self.running_tool
            && self.completed.is_some_and(|t| t >= self.created);
        let failure = self.error.as_ref().filter(|_| writes_failure);
        let mut message = serializer
            .serialize_struct("OpenCodeMessage", fields + usize::from(failure.is_some()))?;
        message.serialize_field("id", &self.id)?;
        message.serialize_field("parent_id", &self.parent_id)?;
        if let Some(ids) = &self.input_message_ids {
            message.serialize_field("input_message_ids", ids)?;
        }
        if let Some(turn) = &self.execution_turn_id {
            message.serialize_field("execution_turn_id", turn)?;
        }
        message.serialize_field("role", &self.role)?;
        if let Some(model) = &self.model {
            message.serialize_field("model", model)?;
        }
        message.serialize_field("text", &self.text)?;
        message.serialize_field("created", &self.created)?;
        message.serialize_field("completed", &self.completed)?;
        message.serialize_field("partial", &self.partial)?;
        if let Some(phase) = self.phase {
            message.serialize_field("phase", phase)?;
        }
        if let Some(error) = failure {
            let safe = crate::application::provider_failure::describe(error);
            let mut failure = serde_json::json!({
                "cause": safe["cause"], "httpStatus": safe["httpStatus"]
            });
            // The turn was broken off, by a human or a restart: no provider refused it.
            if error["type"] == "aborted" {
                failure["interrupted"] = true.into();
            }
            message.serialize_field("terminal_failure", &failure)?;
        }
        message.end()
    }
}

#[cfg(test)]
#[path = "terminal_failure_tests.rs"]
mod terminal_failure_tests;

#[cfg(test)]
#[path = "live_payload_contract_tests.rs"]
mod live_payload_contract_tests;
