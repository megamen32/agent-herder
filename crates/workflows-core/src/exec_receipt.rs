//! Exec receipt descriptors kept in the workflow journal (no argv, env, stdin or output).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use crate::digest::digest;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
}
impl ExecError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            execution_id: None,
        }
    }
    pub fn with_execution_id(mut self, id: impl Into<String>) -> Self {
        self.execution_id = Some(id.into());
        self
    }
}
impl std::fmt::Display for ExecError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for ExecError {}

/// No argv, environment values, stdin or output belong in this descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreparedExec {
    pub execution_id: String,
    pub options_hash: String,
    pub principal: String,
    pub instance: String,
    pub run_id: String,
    pub step_key: String,
    pub policy_generation: String,
    pub timeout_ms: u64,
}

/// The durable journal retains a receipt reference. The bounded result is loaded
/// only for a guest replay and is never serialized into both result and metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecJournal {
    pub options_hash: String,
    #[serde(default)]
    pub resolution_order: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepared: Option<PreparedExec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ExecError>,
    #[serde(skip)]
    pub value: Option<Value>,
}

impl ExecJournal {
    pub fn failed(options_hash: String, error: ExecError) -> Self {
        Self {
            options_hash,
            resolution_order: 0,
            prepared: None,
            error: Some(error),
            value: None,
        }
    }
    pub fn completed(prepared: PreparedExec) -> Self {
        Self {
            options_hash: prepared.options_hash.clone(),
            resolution_order: 0,
            prepared: Some(prepared),
            error: None,
            value: None,
        }
    }
    pub fn guest_response(&self, args: &Value) -> Value {
        let mut response = if self.options_hash != options_hash(args) {
            rejected(ExecError::new(
                "exec_idempotency_conflict",
                "execution parameters changed at an existing workflow step",
            ))
        } else if let Some(error) = &self.error {
            rejected(error.clone())
        } else {
            match &self.value {
                Some(value) => json!({"done":true,"ok":true,"value":value}),
                None => rejected(ExecError::new(
                    "exec_reconcile_required",
                    "saved execution result requires an authorized receipt read",
                )),
            }
        };
        response["resolutionOrder"] = json!(self.resolution_order);
        response
    }
}
fn rejected(error: ExecError) -> Value {
    json!({"done":true,"ok":false,"error":error})
}
pub fn options_hash(args: &Value) -> String {
    digest(&serde_json::to_vec(args).expect("JSON value serializes"))
}

#[cfg(test)]
mod tests {
    use super::{ExecError, ExecJournal, options_hash};
    use serde_json::json;

    #[test]
    fn receipt_hash_and_guest_responses_are_stable() {
        let args = json!({});
        assert_eq!(
            options_hash(&args),
            "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        );
        let receipt = ExecJournal::failed(options_hash(&args), ExecError::new("denied", "no"));
        assert_eq!(
            receipt.guest_response(&args),
            json!({"done":true,"ok":false,"error":{"code":"denied","message":"no"},"resolutionOrder":0})
        );
        assert_eq!(
            receipt.guest_response(&json!({"changed":true}))["error"]["code"],
            "exec_idempotency_conflict"
        );
    }
}
