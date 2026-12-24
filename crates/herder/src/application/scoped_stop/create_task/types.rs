use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::application::scoped_stop) struct Record {
    pub(in crate::application::scoped_stop) kind: String,
    pub(in crate::application::scoped_stop) instance: InstanceRef,
    pub(in crate::application::scoped_stop) session_ref: Option<String>,
    pub(in crate::application::scoped_stop) delivery_task: Option<String>,
    pub(in crate::application::scoped_stop) result: Option<Value>,
    #[serde(default)]
    pub(in crate::application::scoped_stop) root_intent_id: Option<String>,
    #[serde(default)]
    pub(in crate::application::scoped_stop) payload_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::application::scoped_stop) queue_process: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(in crate::application::scoped_stop) queued_payload_bound: bool,
    /// What the caller must know about the create, whatever its outcome.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::application::scoped_stop) warnings: Vec<Value>,
}
pub(in crate::application::scoped_stop) fn result(
    value: Value,
    is_error: bool,
) -> Result<Value, GateError> {
    serde_json::to_value(if is_error {
        CallToolResult::structured_error(value)
    } else {
        CallToolResult::structured(value)
    })
    .map_err(|_| GateError::Store)
}

pub(in crate::application::scoped_stop) fn prompt_unknown(record: &Record) -> bool {
    record.result.as_ref().is_some_and(|result| {
        result["isError"] == true && result["structuredContent"]["prompt"]["effect"] == "unknown"
    })
}
