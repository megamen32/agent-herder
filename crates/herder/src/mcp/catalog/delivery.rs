use super::*;

/// The public cross-host delivery identity. The sender is attribution only;
/// the owner path rechecks the target against its trusted profile and ACL.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeliveryPeer {
    pub host_id: String,
    pub harness: String,
    pub native_session_id: String,
}

/// Exact public delivery envelope. input_id is the durable idempotency key
/// when this envelope is mapped to the existing action-based delivery path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeliveryEnvelope {
    pub settings: Option<crate::domain::turn_settings::TurnSettings>,
    pub target: DeliveryPeer,
    pub sender: DeliveryPeer,
    pub input_id: String,
    pub message: String,
    pub attachments: Option<Vec<InlineAttachment>>,
}

pub(super) fn delivery_schema(mut schema: serde_json::Value) -> serde_json::Value {
    if let Some(branches) = schema
        .get_mut("oneOf")
        .and_then(serde_json::Value::as_array_mut)
    {
        branches.retain(|branch| {
            branch["properties"]["action"]["const"] != serde_json::Value::String("envelope".into())
        });
        branches.push(
            serde_json::to_value(schemars::schema_for!(DeliveryEnvelope))
                .expect("schema serializes"),
        );
    }
    schema
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobList {
    #[serde(rename = "instance_ref", skip_serializing_if = "Option::is_none")]
    pub instance_ref: Option<String>,
    /// Newest jobs to answer (default 20, at most 500).
    pub limit: Option<u32>,
    /// true: whole jobs with results and metadata; otherwise short summary rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobGet {
    #[serde(rename = "instance_ref", skip_serializing_if = "Option::is_none")]
    pub instance_ref: Option<String>,
    pub job_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobCancel {
    #[serde(rename = "instance_ref", skip_serializing_if = "Option::is_none")]
    pub instance_ref: Option<String>,
    pub job_id: String,
}

pub const COORDINATION_TOOLS: &[&str] = &[
    "coordination_note_create",
    "coordination_note_list",
    "coordination_note_get",
    "coordination_note_update",
    "coordination_note_delete",
    "coordination_ownership_read",
    "coordination_ownership_claim",
    "coordination_ownership_answer",
    "project_memory_read",
    "project_memory_write",
    "worker",
    "message_reaction",
    "human_messages",
    "project_digest",
    "project_integration",
    "mailbox_read",
    "mailbox_post",
    "mailbox_list",
    "mailbox_join",
    "mailbox_share",
    "mailbox_invite",
    "goal_set",
    "goal_list",
    "progress_show",
    // Multiplexed names remain internal dispatch aliases until the removal deadline.
    "coordination_note",
];

pub(super) fn object_input_schema(mut schema: serde_json::Value) -> serde_json::Value {
    if let Some(object) = schema.as_object_mut() {
        object
            .entry("type")
            .or_insert_with(|| serde_json::Value::String("object".into()));
    }
    schema
}

pub fn coordination_is_read(name: &str, args: &serde_json::Value) -> bool {
    match name {
        "coordination_note_get" | "coordination_note_list" | "human_messages" => true,
        "mailbox_read" | "mailbox_list" | "goal_list" | "progress_show" | "project_memory_read" => true,
        "coordination_note" => matches!(args["action"].as_str(), Some("list" | "get")),
        "worker" => args["action"] == "list",
        "project_integration" => matches!(args["action"].as_str(), Some("status" | "inventory")),
        "message_reaction" => args.get("ack").is_none(),
        _ => false,
    }
}
