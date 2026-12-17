use super::OpenCodeMessage;
use serde::{Serialize, Serializer, ser::SerializeStruct};

impl Serialize for OpenCodeMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut message = serializer.serialize_struct("OpenCodeMessage", 9)?;
        message.serialize_field("id", &self.id)?;
        message.serialize_field("parent_id", &self.parent_id)?;
        if let Some(ids) = &self.input_message_ids {
            message.serialize_field("input_message_ids", ids)?;
        }
        if let Some(turn) = &self.execution_turn_id {
            message.serialize_field("execution_turn_id", turn)?;
        }
        message.serialize_field("role", &self.role)?;
        message.serialize_field("text", &self.text)?;
        message.serialize_field("created", &self.created)?;
        message.serialize_field("completed", &self.completed)?;
        message.serialize_field("partial", &self.partial)?;
        if let Some(phase) = self.phase {
            message.serialize_field("phase", phase)?;
        }
        if self.role == "assistant"
            && !self.running_tool
            && self.completed.is_some_and(|t| t >= self.created)
        {
            if let Some(error) = &self.error {
                let safe = crate::application::provider_failure::describe(error);
                message.serialize_field(
                    "terminal_failure",
                    &serde_json::json!({
                        "cause": safe["cause"], "httpStatus": safe["httpStatus"]
                    }),
                )?;
            }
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
