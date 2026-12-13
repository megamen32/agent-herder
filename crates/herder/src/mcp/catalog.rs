//! Strict v1 tool catalog and typed input dispatch. No operation is executed here.
use crate::domain::attachment::InlineAttachment;
use crate::domain::resource::{Attachment, ResourceKind, ResourceRef, ResourceScope};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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

fn delivery_schema(mut schema: serde_json::Value) -> serde_json::Value {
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
    pub limit: Option<u32>,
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
    "project_memory",
    "worker",
    "message_reaction",
    "human_messages",
    "project_digest",
    "project_integration",
    // Multiplexed names remain internal dispatch aliases until the removal deadline.
    "coordination_note",
];

fn object_input_schema(mut schema: serde_json::Value) -> serde_json::Value {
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
        "coordination_note" => matches!(args["action"].as_str(), Some("list" | "get")),
        "project_memory" => args["action"] == "read",
        "worker" => args["action"] == "list",
        "project_integration" => matches!(args["action"].as_str(), Some("status" | "inventory")),
        "message_reaction" => args.get("ack").is_none(),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flat {
    pub name: &'static str,
    pub tool: &'static str,
    pub action: Option<&'static str>,
    pub description: &'static str,
    pub read_only: bool,
}

/// Hard deadline for deleting the multiplexed compatibility aliases below.
pub const LEGACY_TOOL_NAMES_REMOVE_AFTER: &str = "2027-01-07";
#[cfg(test)]
const LEGACY_REMOVAL_ITEMS: &[&str] = &[
    "LEGACY_TOOL_NAMES",
    "flat_to_legacy",
    "mixed-version forwarding",
];

pub const LEGACY_TOOL_NAMES: &[&str] = &[
    "discover",
    "sessions",
    "session",
    "create",
    "deliver",
    "resume",
    "stop",
    "search",
    "watch",
    "export",
    "automation",
    "workflow",
    "workflow_block",
    "wait",
    "resource",
    "configure",
    "permission",
    "accounts",
    "human_request",
    "agent_herder_search",
    "session_queue",
    "session_queue_processing_get",
    "session_queue_processing_resume",
    "coordination_note",
    "project_digest",
    "project_memory",
    "worker",
    "project_integration",
];

pub const FLAT: &[Flat] = &[
    Flat {
        name: "discover_nodes",
        tool: "discover",
        action: Some("nodes"),
        description: "Discover configured Herder nodes.",
        read_only: true,
    },
    Flat {
        name: "discover_instances",
        tool: "discover",
        action: Some("instances"),
        description: "Discover owner instances and their availability.",
        read_only: true,
    },
    Flat {
        name: "discover_models",
        tool: "discover",
        action: Some("models"),
        description: "Discover models available on one owner instance.",
        read_only: true,
    },
    Flat {
        name: "discover_projects",
        tool: "discover",
        action: Some("projects"),
        description: "Discover projects available on one owner instance.",
        read_only: true,
    },
    Flat {
        name: "discover_model_quotas",
        tool: "discover",
        action: Some("model_quotas"),
        description: "Read account plan windows and model quota observations.",
        read_only: true,
    },
    Flat {
        name: "session_list",
        tool: "sessions",
        action: Some("list"),
        description: "List registered sessions for an owner instance.",
        read_only: true,
    },
    Flat {
        name: "session_inventory",
        tool: "sessions",
        action: Some("inventory"),
        description: "Read native session inventory from an owner instance.",
        read_only: true,
    },
    Flat {
        name: "session_status",
        tool: "session",
        action: Some("status"),
        description: "Read the status and latest provider failure for a session.",
        read_only: true,
    },
    Flat {
        name: "session_watch_snapshot",
        tool: "session",
        action: Some("watch_snapshot"),
        description: "Read the owner snapshot used for session watch decisions.",
        read_only: true,
    },
    Flat {
        name: "session_resolve",
        tool: "session",
        action: Some("resolve"),
        description: "Resolve a native session identity to its registered session.",
        read_only: true,
    },
    Flat {
        name: "session_archive",
        tool: "session",
        action: Some("archive"),
        description: "Archive an owner session with a request key.",
        read_only: false,
    },
    Flat {
        name: "session_unarchive",
        tool: "session",
        action: Some("unarchive"),
        description: "Unarchive an owner session with a request key.",
        read_only: false,
    },
    Flat {
        name: "session_recent",
        tool: "session",
        action: Some("recent"),
        description: "Read recent turns for a session.",
        read_only: true,
    },
    Flat {
        name: "session_context",
        tool: "session",
        action: Some("context"),
        description: "Read the verified caller's current session context.",
        read_only: true,
    },
    Flat {
        name: "session_messages",
        tool: "session",
        action: Some("messages"),
        description: "Read paginated messages for a session; for OpenCode use cursor last_assistant for its latest assistant reply.",
        read_only: true,
    },
    Flat {
        name: "session_search",
        tool: "session",
        action: Some("search"),
        description: "Search indexed messages in one session with bounded highlighted excerpts and nearby context; never fetches the full transcript.",
        read_only: true,
    },
    Flat {
        name: "session_last_assistant",
        tool: "session",
        action: Some("last_assistant"),
        description: "Read the latest indexed completed assistant answer, excluding intermediate messages and tool calls.",
        read_only: true,
    },
    Flat {
        name: "session_attachment",
        tool: "session",
        action: Some("attachment"),
        description: "Read one attachment from a session message.",
        read_only: true,
    },
    Flat {
        name: "session_register",
        tool: "session",
        action: Some("register"),
        description: "Register a native session with a durable request key.",
        read_only: false,
    },
    Flat {
        name: "session_set_workspace",
        tool: "session",
        action: Some("workspace"),
        description: "Set or clear the advertised workspace for a session.",
        read_only: false,
    },
    Flat {
        name: "session_queue_get",
        tool: "session",
        action: Some("queue_get"),
        description: "Read the queued delivery state for a native session.",
        read_only: true,
    },
    Flat {
        name: "session_queue_resume",
        tool: "session",
        action: Some("queue_resume"),
        description: "Resume one queued delivery by its revision and input key.",
        read_only: false,
    },
    Flat {
        name: "session_create",
        tool: "create",
        action: Some("create"),
        description: "Create a native session and submit its first prompt.",
        read_only: false,
    },
    Flat {
        name: "session_create_named",
        tool: "create",
        action: Some("named"),
        description: "Create a named session in an owner workspace.",
        read_only: false,
    },
    Flat {
        name: "session_create_cloud",
        tool: "create",
        action: Some("cloud"),
        description: "Create a cloud session through the configured owner.",
        read_only: false,
    },
    Flat {
        name: "deliver_message",
        tool: "deliver",
        action: Some("session"),
        description: "Deliver a message to an existing session.",
        read_only: false,
    },
    Flat {
        name: "deliver_reply",
        tool: "deliver",
        action: Some("reply_to"),
        description: "Deliver a reply to the session named by a reply reference.",
        read_only: false,
    },
    Flat {
        name: "deliver_receipt",
        tool: "deliver",
        action: Some("receipt"),
        description: "Read the durable receipt for a delivery request.",
        read_only: true,
    },
    Flat {
        name: "deliver_envelope",
        tool: "deliver",
        action: None,
        description: "Deliver an attributed cross-host envelope using inputId as its idempotency key.",
        read_only: false,
    },
    Flat {
        name: "session_resume",
        tool: "resume",
        action: Some("resume"),
        description: "Resume a stopped session with a request key.",
        read_only: false,
    },
    Flat {
        name: "session_stop",
        tool: "stop",
        action: Some("stop"),
        description: "Stop a session with a request key.",
        read_only: false,
    },
    Flat {
        name: "search_sessions",
        tool: "search",
        action: Some("search"),
        description: "Search registered session metadata.",
        read_only: true,
    },
    Flat {
        name: "search_transcripts",
        tool: "search",
        action: Some("indexed"),
        description: "Search indexed Herder transcripts.",
        read_only: true,
    },
    Flat {
        name: "watch_list",
        tool: "watch",
        action: Some("list"),
        description: "List sessions and pins visible to the caller.",
        read_only: true,
    },
    Flat {
        name: "watch_status",
        tool: "watch",
        action: Some("status"),
        description: "Read watch status and stalled-session observations.",
        read_only: true,
    },
    Flat {
        name: "watch_pin",
        tool: "watch",
        action: Some("pin"),
        description: "Pin a session or owner target for reporting.",
        read_only: false,
    },
    Flat {
        name: "watch_unpin",
        tool: "watch",
        action: Some("unpin"),
        description: "Remove a session or owner target from reporting pins.",
        read_only: false,
    },
    Flat {
        name: "watch_mark_reported",
        tool: "watch",
        action: Some("mark_reported"),
        description: "Mark visible watch results as reported.",
        read_only: false,
    },
    Flat {
        name: "session_export",
        tool: "export",
        action: Some("export"),
        description: "Export an archived session or a Claude Web project supplied by the browser boundary.",
        read_only: true,
    },
    Flat {
        name: "automation_list",
        tool: "automation",
        action: Some("list"),
        description: "List durable automations for a session.",
        read_only: true,
    },
    Flat {
        name: "automation_get",
        tool: "automation",
        action: Some("get"),
        description: "Read one durable automation rule.",
        read_only: true,
    },
    Flat {
        name: "automation_wait_status",
        tool: "automation",
        action: Some("wait_status"),
        description: "Read the status of an automation wait route.",
        read_only: true,
    },
    Flat {
        name: "automation_create",
        tool: "automation",
        action: Some("create"),
        description: "Create and durably arm an automation rule.",
        read_only: false,
    },
    Flat {
        name: "automation_update",
        tool: "automation",
        action: Some("update"),
        description: "Update an automation rule at its expected revision.",
        read_only: false,
    },
    Flat {
        name: "automation_pause",
        tool: "automation",
        action: Some("pause"),
        description: "Pause an automation rule at its expected revision.",
        read_only: false,
    },
    Flat {
        name: "automation_delete",
        tool: "automation",
        action: Some("delete"),
        description: "Delete an automation rule at its expected revision.",
        read_only: false,
    },
    Flat {
        name: "automation_reconcile",
        tool: "automation",
        action: Some("reconcile"),
        description: "Reconcile one automation child event.",
        read_only: false,
    },
    Flat {
        name: "automation_reconcile_process",
        tool: "automation",
        action: Some("reconcile_process"),
        description: "Reconcile a durable process automation.",
        read_only: false,
    },
    Flat {
        name: "automation_cancel_execution",
        tool: "automation",
        action: Some("cancel_execution"),
        description: "Cancel an automation execution by request key.",
        read_only: false,
    },
    Flat {
        name: "workflow_list",
        tool: "workflow",
        action: Some("list"),
        description: "List saved durable workflows. Select any owner running a workflow engine with instance_ref.",
        read_only: true,
    },
    Flat {
        name: "workflow_get",
        tool: "workflow",
        action: Some("get"),
        description: "Read one workflow on the engine selected by instance_ref; use name=example.api for the built-in API reference.",
        read_only: true,
    },
    Flat {
        name: "workflow_status",
        tool: "workflow",
        action: Some("status"),
        description: "Read the status and outcome of a workflow run on the engine selected by instance_ref.",
        read_only: true,
    },
    Flat {
        name: "workflow_save",
        tool: "workflow",
        action: Some("save"),
        description: "Type-check and save a durable workflow on the engine selected by instance_ref.",
        read_only: false,
    },
    Flat {
        name: "workflow_run",
        tool: "workflow",
        action: Some("run"),
        description: "Run a saved workflow with stable name and arguments on the engine selected by instance_ref.",
        read_only: false,
    },
    Flat {
        name: "workflow_cancel",
        tool: "workflow",
        action: Some("cancel"),
        description: "Cancel a durable workflow run on the engine selected by instance_ref.",
        read_only: false,
    },
    Flat {
        name: "workflow_trigger",
        tool: "workflow",
        action: Some("trigger"),
        description: "Trigger saved workflows from an event.",
        read_only: false,
    },
    Flat {
        name: "workflow_delete",
        tool: "workflow",
        action: Some("delete"),
        description: "Delete a saved workflow at its expected revision.",
        read_only: false,
    },
    Flat {
        name: "workflow_revisions",
        tool: "workflow",
        action: Some("revisions"),
        description: "List exact saved source revisions of one workflow.",
        read_only: true,
    },
    Flat {
        name: "workflow_runs",
        tool: "workflow",
        action: Some("runs"),
        description: "List active or historical workflow executions.",
        read_only: true,
    },
    Flat {
        name: "workflow_automations",
        tool: "workflow",
        action: Some("automations"),
        description: "List trigger automations separately from executions.",
        read_only: true,
    },
    Flat {
        name: "workflow_automation_update",
        tool: "workflow",
        action: Some("automation_update"),
        description: "Enable or disable a workflow trigger automation at its revision.",
        read_only: false,
    },
    Flat {
        name: "workflow_state_list",
        tool: "workflow",
        action: Some("state_list"),
        description: "List redacted durable state for one workflow.",
        read_only: true,
    },
    Flat {
        name: "workflow_state_set",
        tool: "workflow",
        action: Some("state_set"),
        description: "Set durable workflow state at an optional expected revision. For a secret, metadata.httpOrigin grants HTTP use at that exact HTTPS origin.",
        read_only: false,
    },
    Flat {
        name: "workflow_state_delete",
        tool: "workflow",
        action: Some("state_delete"),
        description: "Delete durable workflow state at its expected revision.",
        read_only: false,
    },
    Flat {
        name: "workflow_graph",
        tool: "workflow",
        action: Some("graph"),
        description: "Read a derived inspection graph for a definition or execution.",
        read_only: true,
    },
    Flat {
        name: "workflow_resume",
        tool: "workflow",
        action: Some("resume"),
        description: "Resume a failed or cancelled durable workflow run. Reconcile an external effect only with its exact saved call identity and an independently verified successful result.",
        read_only: false,
    },
    Flat {
        name: "workflow_answer",
        tool: "workflow",
        action: Some("answer"),
        description: "Answer one question of a workflow run that is waiting for the human.",
        read_only: false,
    },
    Flat {
        name: "workflow_artifact",
        tool: "workflow",
        action: Some("artifact"),
        description: "Read one artifact produced by a durable workflow run.",
        read_only: true,
    },
    Flat {
        name: "workflow_block_list",
        tool: "workflow_block",
        action: Some("list"),
        description: "List reusable workflow blocks.",
        read_only: true,
    },
    Flat {
        name: "workflow_block_get",
        tool: "workflow_block",
        action: Some("get"),
        description: "Read one reusable workflow block.",
        read_only: true,
    },
    Flat {
        name: "workflow_block_save",
        tool: "workflow_block",
        action: Some("save"),
        description: "Save a typed reusable workflow block.",
        read_only: false,
    },
    Flat {
        name: "wait_register",
        tool: "wait",
        action: Some("register"),
        description: "Register a durable wake for a session and end the turn.",
        read_only: false,
    },
    Flat {
        name: "wait_await",
        tool: "wait",
        action: Some("await"),
        description: "Wait for a session or workflow run and return its outcome; tasks-capable clients run this in the background.",
        read_only: true,
    },
    Flat {
        name: "resource_list",
        tool: "resource",
        action: Some("list"),
        description: "List registered resources in a scope.",
        read_only: true,
    },
    Flat {
        name: "resource_get",
        tool: "resource",
        action: Some("get"),
        description: "Read one registered resource.",
        read_only: true,
    },
    Flat {
        name: "resource_status",
        tool: "resource",
        action: Some("status"),
        description: "Read resource lease and occupancy status.",
        read_only: true,
    },
    Flat {
        name: "resource_register",
        tool: "resource",
        action: Some("register"),
        description: "Register a resource identity and authority.",
        read_only: false,
    },
    Flat {
        name: "resource_update",
        tool: "resource",
        action: Some("update"),
        description: "Update a resource at its expected revision.",
        read_only: false,
    },
    Flat {
        name: "resource_claim",
        tool: "resource",
        action: Some("claim"),
        description: "Claim a resource for a purpose.",
        read_only: false,
    },
    Flat {
        name: "resource_renew",
        tool: "resource",
        action: Some("renew"),
        description: "Renew an owned resource claim.",
        read_only: false,
    },
    Flat {
        name: "resource_release",
        tool: "resource",
        action: Some("release"),
        description: "Release an owned resource claim.",
        read_only: false,
    },
    Flat {
        name: "resource_declare",
        tool: "resource",
        action: Some("declare"),
        description: "Set or remove an advisory resource declaration.",
        read_only: false,
    },
    Flat {
        name: "resource_bind",
        tool: "resource",
        action: Some("bind"),
        description: "Bind a resource claim to a supervised execution.",
        read_only: false,
    },
    Flat {
        name: "resource_acquire",
        tool: "resource",
        action: Some("acquire"),
        description: "Acquire a FIFO resource lease.",
        read_only: false,
    },
    Flat {
        name: "resource_heartbeat",
        tool: "resource",
        action: Some("heartbeat"),
        description: "Renew a FIFO resource lease heartbeat.",
        read_only: false,
    },
    Flat {
        name: "resource_lease_release",
        tool: "resource",
        action: Some("lease_release"),
        description: "Release a FIFO resource lease.",
        read_only: false,
    },
    Flat {
        name: "resource_cancel",
        tool: "resource",
        action: Some("cancel"),
        description: "Cancel a queued FIFO resource request.",
        read_only: false,
    },
    Flat {
        name: "config_get",
        tool: "configure",
        action: Some("get"),
        description: "Read one scoped configuration value.",
        read_only: true,
    },
    Flat {
        name: "config_set",
        tool: "configure",
        action: Some("set"),
        description: "Set one scoped configuration value at its expected revision.",
        read_only: false,
    },
    Flat {
        name: "session_set_settings",
        tool: "configure",
        action: Some("set_session"),
        description: "Update settings for the next turn of a session.",
        read_only: false,
    },
    Flat {
        name: "permission_get",
        tool: "permission",
        action: Some("get"),
        description: "Read one pending permission request.",
        read_only: true,
    },
    Flat {
        name: "permission_respond",
        tool: "permission",
        action: Some("respond"),
        description: "Respond to a permission request with a durable request key.",
        read_only: false,
    },
    Flat {
        name: "account_list",
        tool: "accounts",
        action: Some("list"),
        description: "List configured provider accounts.",
        read_only: true,
    },
    Flat {
        name: "human_request_create",
        tool: "human_request",
        action: Some("create"),
        description: "Create a durable request for a human answer.",
        read_only: false,
    },
    Flat {
        name: "human_request_get",
        tool: "human_request",
        action: Some("get"),
        description: "Read a durable human request and optional answer.",
        read_only: true,
    },
    Flat {
        name: "human_request_resolve",
        tool: "human_request",
        action: Some("resolve"),
        description: "Resolve a durable human request.",
        read_only: false,
    },
    Flat {
        name: "human_request_resolve_interactive",
        tool: "human_request",
        action: Some("resolve_interactive"),
        description: "Resolve a human request through MCP elicitation.",
        read_only: false,
    },
    Flat {
        name: "job_list",
        tool: "job_list",
        action: None,
        description: "List durable workflow jobs for an owner instance.",
        read_only: true,
    },
    Flat {
        name: "job_get",
        tool: "job_get",
        action: None,
        description: "Read one durable workflow job.",
        read_only: true,
    },
    Flat {
        name: "job_cancel",
        tool: "job_cancel",
        action: None,
        description: "Cancel one durable workflow job.",
        read_only: false,
    },
    Flat {
        name: "coordination_note_create",
        tool: "coordination_note_create",
        action: None,
        description: "Create a scoped coordination note.",
        read_only: false,
    },
    Flat {
        name: "coordination_note_list",
        tool: "coordination_note_list",
        action: None,
        description: "List coordination notes visible in a workspace or globally.",
        read_only: true,
    },
    Flat {
        name: "coordination_note_get",
        tool: "coordination_note_get",
        action: None,
        description: "Read one coordination note by noteId.",
        read_only: true,
    },
    Flat {
        name: "coordination_note_update",
        tool: "coordination_note_update",
        action: None,
        description: "Update an authored coordination note.",
        read_only: false,
    },
    Flat {
        name: "coordination_note_delete",
        tool: "coordination_note_delete",
        action: None,
        description: "Delete an authored coordination note.",
        read_only: false,
    },
    Flat {
        name: "coordination_ownership_read",
        tool: "coordination_ownership_read",
        action: None,
        description: "Read open coordination ownership questions.",
        read_only: false,
    },
    Flat {
        name: "coordination_ownership_claim",
        tool: "coordination_ownership_claim",
        action: None,
        description: "Claim a coordination ownership question.",
        read_only: false,
    },
    Flat {
        name: "coordination_ownership_answer",
        tool: "coordination_ownership_answer",
        action: None,
        description: "Answer a coordination ownership question.",
        read_only: false,
    },
    Flat {
        name: "message_reaction",
        tool: "message_reaction",
        action: None,
        description: "Read or acknowledge reactions on a message.",
        read_only: false,
    },
    Flat {
        name: "human_messages",
        tool: "human_messages",
        action: None,
        description: "Read authorized human messages or verify a cited envelope.",
        read_only: true,
    },
    Flat {
        name: "project_digest_presence",
        tool: "project_digest",
        action: Some("presence"),
        description: "Record a quiet window for project digest delivery.",
        read_only: false,
    },
    Flat {
        name: "project_digest_queue",
        tool: "project_digest",
        action: Some("queue"),
        description: "Queue one project digest update by id.",
        read_only: false,
    },
    Flat {
        name: "project_digest_flush",
        tool: "project_digest",
        action: Some("flush"),
        description: "Flush one queued project digest batch.",
        read_only: false,
    },
    Flat {
        name: "project_memory_read",
        tool: "project_memory",
        action: Some("read"),
        description: "Read project memory and its revision.",
        read_only: true,
    },
    Flat {
        name: "project_memory_write",
        tool: "project_memory",
        action: Some("write"),
        description: "Write project memory at an expected revision.",
        read_only: false,
    },
    Flat {
        name: "worker_list",
        tool: "worker",
        action: Some("list"),
        description: "List tracked project workers.",
        read_only: true,
    },
    Flat {
        name: "worker_update",
        tool: "worker",
        action: Some("update"),
        description: "Update a tracked worker state and pull requests.",
        read_only: false,
    },
    Flat {
        name: "worker_resolve",
        tool: "worker",
        action: Some("resolve"),
        description: "Resolve a tracked worker as done.",
        read_only: false,
    },
    Flat {
        name: "worker_reopen",
        tool: "worker",
        action: Some("reopen"),
        description: "Reopen a tracked worker as working.",
        read_only: false,
    },
    Flat {
        name: "project_integration_status",
        tool: "project_integration",
        action: Some("status"),
        description: "Read release bridge status for a project.",
        read_only: true,
    },
    Flat {
        name: "project_integration_inventory",
        tool: "project_integration",
        action: Some("inventory"),
        description: "Read project worktree inventory for a target.",
        read_only: true,
    },
];

pub const TOOL_NAMES: &[&str] = &[
    "discover_nodes",
    "discover_instances",
    "discover_models",
    "discover_projects",
    "discover_model_quotas",
    "session_list",
    "session_inventory",
    "session_status",
    "session_watch_snapshot",
    "session_resolve",
    "session_archive",
    "session_unarchive",
    "session_recent",
    "session_context",
    "session_messages",
    "session_search",
    "session_last_assistant",
    "session_attachment",
    "session_register",
    "session_set_workspace",
    "session_queue_get",
    "session_queue_resume",
    "session_create",
    "session_create_named",
    "session_create_cloud",
    "deliver_message",
    "deliver_reply",
    "deliver_receipt",
    "deliver_envelope",
    "session_resume",
    "session_stop",
    "search_sessions",
    "search_transcripts",
    "watch_list",
    "watch_status",
    "watch_pin",
    "watch_unpin",
    "watch_mark_reported",
    "session_export",
    "automation_list",
    "automation_get",
    "automation_wait_status",
    "automation_create",
    "automation_update",
    "automation_pause",
    "automation_delete",
    "automation_reconcile",
    "automation_reconcile_process",
    "automation_cancel_execution",
    "workflow_list",
    "workflow_get",
    "workflow_status",
    "workflow_save",
    "workflow_run",
    "workflow_cancel",
    "workflow_trigger",
    "workflow_delete",
    "workflow_revisions",
    "workflow_runs",
    "workflow_automations",
    "workflow_automation_update",
    "workflow_state_list",
    "workflow_state_set",
    "workflow_state_delete",
    "workflow_graph",
    "workflow_resume",
    "workflow_answer",
    "workflow_artifact",
    "workflow_block_list",
    "workflow_block_get",
    "workflow_block_save",
    "wait_register",
    "wait_await",
    "resource_list",
    "resource_get",
    "resource_status",
    "resource_register",
    "resource_update",
    "resource_claim",
    "resource_renew",
    "resource_release",
    "resource_declare",
    "resource_bind",
    "resource_acquire",
    "resource_heartbeat",
    "resource_lease_release",
    "resource_cancel",
    "config_get",
    "config_set",
    "session_set_settings",
    "permission_get",
    "permission_respond",
    "account_list",
    "human_request_create",
    "human_request_get",
    "human_request_resolve",
    "human_request_resolve_interactive",
    "job_list",
    "job_get",
    "job_cancel",
    "coordination_note_create",
    "coordination_note_list",
    "coordination_note_get",
    "coordination_note_update",
    "coordination_note_delete",
    "coordination_ownership_read",
    "coordination_ownership_claim",
    "coordination_ownership_answer",
    "message_reaction",
    "human_messages",
    "project_digest_presence",
    "project_digest_queue",
    "project_digest_flush",
    "project_memory_read",
    "project_memory_write",
    "worker_list",
    "worker_update",
    "worker_resolve",
    "worker_reopen",
    "project_integration_status",
    "project_integration_inventory",
];

fn collect_refs(value: &serde_json::Value, refs: &mut std::collections::BTreeSet<String>) {
    match value {
        serde_json::Value::Object(object) => {
            if let Some(reference) = object.get("$ref").and_then(serde_json::Value::as_str) {
                refs.insert(reference.to_owned());
            }
            for value in object.values() {
                collect_refs(value, refs);
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                collect_refs(value, refs);
            }
        }
        _ => {}
    }
}

fn prune_definitions(schema: &mut serde_json::Value) {
    for key in ["$defs", "definitions"] {
        let Some(definitions) = schema.as_object_mut().and_then(|object| object.remove(key)) else {
            continue;
        };
        let Some(definitions) = definitions.as_object() else {
            schema
                .as_object_mut()
                .expect("schema object")
                .insert(key.into(), definitions);
            continue;
        };
        let mut refs = std::collections::BTreeSet::new();
        collect_refs(schema, &mut refs);
        let mut needed = std::collections::BTreeSet::new();
        let prefix = format!("{key}/");
        while let Some(reference) = refs.pop_first() {
            let Some(name) = reference
                .strip_prefix("#/")
                .and_then(|path| path.strip_prefix(&prefix))
            else {
                continue;
            };
            if !needed.insert(name.to_owned()) {
                continue;
            }
            if let Some(definition) = definitions.get(name) {
                collect_refs(definition, &mut refs);
            }
        }
        let kept = definitions
            .iter()
            .filter(|(name, _)| needed.contains(*name))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect::<serde_json::Map<_, _>>();
        schema
            .as_object_mut()
            .expect("schema object")
            .insert(key.into(), serde_json::Value::Object(kept));
    }
}

/// Reduce a tagged legacy schema to the exact action variant advertised by a flat tool.
pub fn variant_schema(schema: serde_json::Value, action: &str) -> serde_json::Value {
    let root_defs = schema.get("$defs").cloned();
    let root_definitions = schema.get("definitions").cloned();
    let Some(branch) = schema
        .get("oneOf")
        .and_then(serde_json::Value::as_array)
        .and_then(|branches| {
            branches.iter().find(|branch| {
                branch["properties"]["action"]["const"] == action
                    || branch["properties"]["action"]["enum"]
                        .as_array()
                        .is_some_and(|values| values.len() == 1 && values[0] == action)
            })
        })
        .cloned()
    else {
        return schema;
    };
    let mut branch = branch;
    if let Some(definitions) = root_defs {
        branch["$defs"] = definitions;
    }
    if let Some(definitions) = root_definitions {
        branch["definitions"] = definitions;
    }
    if let Some(properties) = branch["properties"].as_object_mut() {
        properties.remove("action");
    }
    if let Some(required) = branch["required"].as_array_mut() {
        required.retain(|value| value != "action");
    }
    prune_definitions(&mut branch);
    branch
}

fn flat(name: &str) -> Option<Flat> {
    FLAT.iter().copied().find(|row| row.name == name)
}

pub fn routed_tool(name: &str) -> &str {
    match name {
        "agent_herder_search" => return "search",
        "session_queue" | "session_queue_processing_get" | "session_queue_processing_resume" => {
            return "session";
        }
        _ => {}
    }
    flat(name).map_or(name, |row| row.tool)
}

pub fn routed_action(name: &str, input: &serde_json::Value) -> Option<String> {
    if name == "agent_herder_search" {
        return Some("indexed".into());
    }
    if matches!(
        name,
        "session_queue_processing_get" | "session_queue_processing_resume"
    ) {
        return Some(
            if name.ends_with("_get") {
                "queue_get"
            } else {
                "queue_resume"
            }
            .into(),
        );
    }
    if name == "session_queue" {
        return match input.get("action").and_then(serde_json::Value::as_str) {
            Some("get") => Some("queue_get".into()),
            Some("resume") => Some("queue_resume".into()),
            _ => None,
        };
    }
    flat(name)
        .and_then(|row| row.action.map(str::to_owned))
        .or_else(|| {
            input
                .get("action")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        })
}

fn legacy_flat(name: &str, input: &serde_json::Value) -> Option<Flat> {
    if name == "agent_herder_search" {
        return flat("search_transcripts");
    }
    if name == "session_queue" {
        return match input["action"].as_str() {
            Some("get") => flat("session_queue_get"),
            Some("resume") => flat("session_queue_resume"),
            _ => None,
        };
    }
    if matches!(
        name,
        "session_queue_processing_get" | "session_queue_processing_resume"
    ) {
        return flat(if name.ends_with("_get") {
            "session_queue_get"
        } else {
            "session_queue_resume"
        });
    }
    if name == "search"
        && (input["scope"] == "indexed" || input["mode"].is_string() || input["mode"].is_object())
    {
        return flat("search_transcripts");
    }
    if name == "export" && input.get("action").is_none() {
        return flat("session_export");
    }
    if name == "deliver" && input.get("action").is_none() {
        return flat("deliver_envelope");
    }
    if name == "coordination_note" {
        return input["action"]
            .as_str()
            .and_then(|action| flat(&format!("coordination_note_{action}")));
    }
    if name == "project_digest" {
        return input["action"]
            .as_str()
            .and_then(|action| flat(&format!("project_digest_{action}")));
    }
    if let Some(action) = input["action"].as_str() {
        if name == "project_memory" || name == "worker" || name == "project_integration" {
            return flat(&format!("{name}_{action}"));
        }
        return FLAT
            .iter()
            .copied()
            .find(|row| row.tool == name && row.action == Some(action));
    }
    None
}

pub fn legacy_deprecation(name: &str, input: &serde_json::Value) -> Option<serde_json::Value> {
    legacy_flat(name, input).map(|row| {
        let mut hint = serde_json::json!({
            "use": row.name,
            "removed_after": LEGACY_TOOL_NAMES_REMOVE_AFTER,
        });
        if name == "search" && input["action"] == "search" && input["mode"].is_string() {
            hint["argument_renames"] = serde_json::json!({"project_ref":"project"});
        }
        hint
    })
}

/// Translate a flat name for a peer that still exposes the multiplexed catalog.
pub fn flat_to_legacy(
    name: &str,
    mut args: serde_json::Value,
) -> Option<(&'static str, serde_json::Value)> {
    let row = flat(name)?;
    if let Some(action) = row.action {
        args.as_object_mut()?
            .insert("action".into(), serde_json::Value::String(action.into()));
    }
    Some((row.tool, args))
}

// Discovery and input dispatch both come from this declaration. Dispatch only
// parses and classifies requests; it never executes an operation.
macro_rules! catalog {
    ($( $name:literal => $variant:ident($ty:ty) { read: [$($read:literal),* $(,)?], mutate: [$($write:literal),* $(,)?] } ),* $(,)?) => {
        #[derive(Debug, Clone, PartialEq)]
        pub enum Request { $($variant($ty)),*, Coordination { name: &'static str, arguments: serde_json::Value } }
        pub fn legacy_schema(name: &str) -> Option<serde_json::Value> {
            Some(match name {
                $($name => {
                    let schema = serde_json::to_value(schemars::schema_for!($ty)).expect("schema serializes");
                    if $name == "deliver" { delivery_schema(schema) } else if $name == "export" { export_schema(schema) } else { schema }
                }),*
                "agent_herder_search" => serde_json::to_value(schemars::schema_for!(IndexedSearch)).expect("schema serializes"),
                _ => return None,
            })
        }
        pub fn action_access(tool: &str, action: &str) -> Option<Access> {
            match tool {
                $($name => match action {
                    $( $read => Some(Access::Read), )*
                    $( $write => Some(Access::Mutate), )*
                    _ => None,
                }),*
                _ => None,
            }
        }
        pub const CATALOG_ACTIONS: &[(&str, &str, Access)] = &[
            $(
                $(($name, $read, Access::Read),)*
                $(($name, $write, Access::Mutate),)*
            )*
        ];
        pub fn discovery() -> Vec<ToolDefinition> {
            FLAT.iter().map(|row| {
                let mut schema = flat_schema(row);
                crate::mcp::lax_int::widen_integers(&mut schema);
                ToolDefinition { name: row.name, description: row.description, read_only_hint: row.read_only, input_schema: object_input_schema(schema) }
            }).collect()
        }
        pub fn dispatch(mut name: &str, input: serde_json::Value) -> Result<Dispatched, DispatchError> {
            let mut input = input;
            let flat_request = flat(name).is_some();
            if let Some(row) = flat(name) {
                let fields = input.as_object_mut().ok_or(DispatchError::UnclassifiedAction)?;
                if fields.contains_key("action") {
                    return Err(DispatchError::InvalidArguments(format!("tool {} does not accept action", row.name)));
                }
                if let Some(action) = row.action {
                    fields.insert("action".into(), serde_json::Value::String(action.into()));
                }
                name = row.tool;
            }
            if name == "deliver"
                && input.get("action").is_none()
                && ["target", "sender", "inputId", "message"].iter().any(|key| input.get(*key).is_some())
            {
                let envelope = serde_json::from_value::<DeliveryEnvelope>(input)
                    .map_err(DispatchError::InvalidInput)?;
                return Ok(Dispatched {
                    request: Request::Deliver(Deliver::Envelope {
                        settings: envelope.settings,
                        target: envelope.target,
                        sender: envelope.sender,
                        input_id: envelope.input_id,
                        message: envelope.message,
                        attachments: envelope.attachments,
                    }),
                    access: Access::Mutate,
                });
            }
            if let Some(&name) = COORDINATION_TOOLS.iter().find(|&&tool| tool == name) {
                if !input.is_object() {
                    return Err(DispatchError::UnclassifiedAction);
                }
                let access = if coordination_is_read(name, &input) { Access::Read } else { Access::Mutate };
                return Ok(Dispatched { request: Request::Coordination { name, arguments: input }, access });
            }
            if !flat_request && (name == "agent_herder_search" || (name == "search" && input.get("scope").and_then(|s| s.as_str()) == Some("indexed"))) {
                let fields = input.as_object_mut().ok_or(DispatchError::UnclassifiedAction)?;
                fields.remove("scope");
                let filters = serde_json::from_value(input).map_err(DispatchError::InvalidInput)?;
                return Ok(Dispatched { request: Request::Search(Search::Indexed(filters)), access: Access::Read });
            }
            let name = match name {
                "session_queue" => {
                    if input.get("action").is_none() || !input.is_object() { return Err(DispatchError::UnclassifiedAction); }
                    input["action"] = serde_json::json!(if input["action"] == "get" {"queue_get"} else if input["action"] == "resume" {"queue_resume"} else {return Err(DispatchError::UnclassifiedAction)});
                    "session"
                }
                "session_queue_processing_get" | "session_queue_processing_resume" => {
                    if input.get("action").is_some() || !input.is_object() { return Err(DispatchError::UnclassifiedAction); }
                    input["action"] = serde_json::json!(if name.ends_with("_get") {"queue_get"} else {"queue_resume"});
                    "session"
                }
                other => other,
            };
            if name == "export" && input.get("action").is_none() && (input.get("sessionId").is_some() || input.get("session_ref").is_some()) { input["action"] = serde_json::json!("export"); }
            if !flat_request && name == "search" && input["action"] == "search" && input.get("mode").is_some() {
                input["action"] = serde_json::json!("indexed");
                if let Some(project) = input.as_object_mut().unwrap().remove("project_ref") { input["project"] = project; }
            }
            let action = match name {
                "job_list" => Some("list"),
                "job_get" => Some("get"),
                "job_cancel" => Some("cancel"),
                _ => input.get("action").and_then(|v| v.as_str()),
            }.map(str::to_owned);
            match name {
                $($name => {
                    // LLM clients spell integers as strings; rewrite exactly the
                    // properties this tool's advertised schema declares as integers.
                    let mut schema = serde_json::to_value(schemars::schema_for!($ty)).expect("schema serializes");
                    schema = if $name == "deliver" { delivery_schema(schema) } else if $name == "export" { export_schema(schema) } else { schema };
                    crate::mcp::lax_int::widen_integers(&mut schema);
                    let mut input = input;
                    crate::mcp::lax_int::coerce_integer_strings(&schema, &mut input);
                    let request = serde_json::from_value::<$ty>(input)
                        .map(Request::$variant).map_err(DispatchError::InvalidInput)?;
                    let access = match action.as_deref() {
                        $(Some($read) => Access::Read,)*
                        $(Some($write) => Access::Mutate,)*
                        _ => return Err(DispatchError::UnclassifiedAction),
                    };
                    Ok(Dispatched { request, access })
                }),*,
                _ => Err(DispatchError::UnknownTool),
            }
        }
    };
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: &'static str,
    pub description: &'static str,
    pub read_only_hint: bool,
    pub input_schema: serde_json::Value,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Mutate,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Dispatched {
    pub request: Request,
    pub access: Access,
}
#[derive(Debug)]
pub enum DispatchError {
    UnknownTool,
    InvalidInput(serde_json::Error),
    InvalidArguments(String),
    UnclassifiedAction,
}

catalog! {
    "discover" => Discover(Discover) { read: ["nodes", "instances", "models", "projects", "model_quotas"], mutate: [] },
    "sessions" => Sessions(Sessions) { read: ["list", "inventory"], mutate: [] },
    "session" => Session(Session) { read: ["recent", "context", "messages", "search", "last_assistant", "attachment", "resolve", "watch_snapshot", "status", "queue_get"], mutate: ["archive", "unarchive", "register", "workspace", "queue_resume"] },
    "create" => Create(Create) { read: [], mutate: ["create","named","cloud"] },
    "deliver" => Deliver(Deliver) { read: ["receipt"], mutate: ["session", "reply_to"] },
    "resume" => Resume(Resume) { read: [], mutate: ["resume"] },
    "stop" => Stop(Stop) { read: [], mutate: ["stop"] },
    "search" => Search(Search) { read: ["search","indexed"], mutate: [] },
    "watch" => Watch(Watch) { read: ["list","status"], mutate: ["pin","unpin","mark_reported"] },
    "export" => Export(Export) { read: ["export"], mutate: [] },
    "automation" => Automation(Automation) { read: ["list", "get", "wait_status"], mutate: ["create", "update", "pause", "delete", "reconcile", "reconcile_process", "cancel_execution"] },
    "workflow" => Workflow(Workflow) { read: ["list", "get", "status", "revisions", "runs", "automations", "state_list", "graph", "artifact"], mutate: ["save", "run", "cancel", "trigger", "delete", "automation_update", "state_set", "state_delete", "resume", "answer"] },
    "workflow_block" => Block(Block) { read: ["list", "get"], mutate: ["save"] },
    "wait" => Wait(Wait) { read: ["await"], mutate: ["register"] },
    "resource" => Resource(Resource) { read: ["list", "get", "status"], mutate: ["register", "update", "claim", "renew", "release", "declare", "bind", "acquire", "heartbeat", "lease_release", "cancel"] },
    "configure" => Configure(Configure) { read: ["get"], mutate: ["set","set_session"] },
    "permission" => Permission(Permission) { read: ["get"], mutate: ["respond"] },
    "accounts" => Accounts(Accounts) { read: ["list"], mutate: [] },
    "human_request" => HumanRequest(HumanRequest) { read: ["get"], mutate: ["create", "resolve", "resolve_interactive"] },
    "job_list" => JobList(JobList) { read: ["list"], mutate: [] },
    "job_get" => JobGet(JobGet) { read: ["get"], mutate: [] },
    "job_cancel" => JobCancel(JobCancel) { read: [], mutate: ["cancel"] },
}

// Schema mirrors for domain types owned outside the MCP module. Serde remains
// the dispatch authority; conformance tests cover the mirrored representations.
#[allow(dead_code)]
mod domain_schema {
    use schemars::JsonSchema;
    #[derive(JsonSchema)]
    #[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
    pub enum Scope {
        Global,
        Project { project_ref: String },
        Node { node_ref: String },
    }
    #[derive(JsonSchema)]
    #[serde(
        tag = "type",
        content = "name",
        rename_all = "snake_case",
        deny_unknown_fields
    )]
    pub enum Kind {
        Workspace,
        Deployment,
        Device,
        Plan,
        Other(String),
    }
    #[derive(JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum Availability {
        Available,
        Unavailable,
        Unknown,
    }
    #[derive(JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Attachment {
        node_ref: String,
        route_ref: Option<String>,
        availability: Availability,
        observed_at: String,
    }
}
macro_rules! schema_as {
    ($actual:ty => $mirror:ty) => {
        impl schemars::JsonSchema for $actual {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                <$mirror as schemars::JsonSchema>::schema_name()
            }
            fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
                <$mirror as schemars::JsonSchema>::json_schema(generator)
            }
        }
    };
}
schema_as!(ResourceRef => String);
schema_as!(ResourceScope => domain_schema::Scope);
schema_as!(ResourceKind => domain_schema::Kind);
schema_as!(Attachment => domain_schema::Attachment);

macro_rules! actions {
    ($name:ident { $($variant:ident $( { $($(#[$field_meta:meta])* $field:ident : $ty:ty),* $(,)? } )?),* $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
        pub enum $name { $($variant $( { $($(#[$field_meta])* $field: $ty),* } )?),* }
    };
}

actions!(Discover {
    ModelQuotas {},
    Nodes {},
    Instances { node_ref: Option<String> },
    Models { instance_ref: String },
    Projects { instance_ref: Option<String> },
});
actions!(Sessions {
    // Read metadata from the owner's fixed Codex profile. Thread IDs are descriptive.
    Inventory {
        node_ref: String, instance_ref: String, cwd: Option<String>, cursor: Option<String>,
        limit: Option<u32>, updated_since_ms: Option<i64>, archived: Option<bool>,
    },
    List {
        project_ref: Option<String>, node_ref: Option<String>, instance_ref: Option<String>, cursor: Option<String>, scope: Option<String>, archived: Option<bool>, parent: Option<String>,
        /// Keep only the newest N rows (by last activity). Omit for all rows.
        limit: Option<u32>,
        /// Keep only rows with this status, e.g. running, idle, completed, failed.
        status: Option<String>,
    },
});
actions!(Accounts {
    List {
        harness: Option<String>,
        instance: Option<String>,
        provider: Option<String>,
        account: Option<String>,
    },
});
/// An advertised working location. This declaration does not acquire filesystem
/// ownership, change the delivery route, or prove the caller's session identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionWorkspace {
    pub node_ref: String,
    pub path: String,
    pub project_ref: Option<String>,
    pub purpose: Option<String>,
}

fn session_search_limit() -> u32 {
    5
}

fn session_search_around() -> u32 {
    1
}

fn bounded_search_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    let value = u32::deserialize(deserializer)?;
    if (1..=20).contains(&value) {
        Ok(value)
    } else {
        Err(serde::de::Error::custom("limit must be between 1 and 20"))
    }
}

fn bounded_search_around<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    let value = u32::deserialize(deserializer)?;
    if value <= 3 {
        Ok(value)
    } else {
        Err(serde::de::Error::custom("around must be between 0 and 3"))
    }
}

actions!(Session {
    Status {session_ref:String},
    WatchSnapshot {session_ref:String},
    Resolve { harness: String, native_session_id: String, node_ref: Option<String> },
    Archive { session_ref: String, request_key: String },
    Unarchive { session_ref: String, request_key: String },
    Recent { session_ref: String, cursor: Option<String> },
    Context { session_ref: Option<String> },
    Messages { session_ref: String, cursor: Option<String> },
    Search {
        session_ref: String,
        query: String,
        #[serde(default = "session_search_limit", deserialize_with = "bounded_search_limit")]
        #[schemars(range(min = 1, max = 20))]
        limit: u32,
        #[serde(default = "session_search_around", deserialize_with = "bounded_search_around")]
        #[schemars(range(min = 0, max = 3))]
        around: u32,
    },
    LastAssistant { session_ref: String },
    Attachment { session_ref: String, message_id: String, attachment_id: String },
    Register { instance_ref: String, native_session_id: String, workspace: Option<SessionWorkspace>, request_key: String, cloud_completion: Option<crate::application::claude_web_parent::CloudCompletion> },
    Workspace { session_ref: String, workspace: Option<SessionWorkspace>, request_key: String },
    QueueGet { #[serde(rename = "hostId")] host_id: String, harness: String, #[serde(rename = "sessionId")] session_id: String },
    QueueResume { #[serde(rename = "hostId")] host_id: String, harness: String, #[serde(rename = "sessionId")] session_id: String, #[serde(rename = "inputId")] input_id: String, #[serde(rename = "expectedRevision")] expected_revision: u64 },
});
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Create {
    Named {
        instance_ref: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        recover_only: bool,
        cwd: String,
        model: Option<String>,
        #[serde(rename = "reasoningEffort")]
        reasoning_effort: Option<String>,
        #[serde(rename = "serviceTier")]
        service_tier: Option<String>,
    },
    Create {
        /// Notify the authenticated parent after a terminal turn, or opt out with "none".
        on_complete: Option<OnComplete>,
        sender: Option<DeliveryPeer>,
        settings: Option<crate::domain::turn_settings::TurnSettings>,
        instance_ref: String,
        #[serde(alias = "cwd")]
        project_ref: Option<String>,
        model: Option<String>,
        #[serde(rename = "reasoningEffort")]
        reasoning_effort: Option<String>,
        #[serde(rename = "serviceTier")]
        service_tier: Option<String>,
        prompt: String,
        attachments: Option<Vec<InlineAttachment>>,
        request_key: String,
    },
    Cloud {
        repo: Option<String>,
        host: Option<String>,
        path: Option<String>,
        mode: Option<String>,
        #[serde(rename = "envId")]
        env_id: Option<String>,
        account: Option<String>,
        branch: Option<String>,
        attempts: Option<u8>,
        prompt: String,
        name: String,
        sender: DeliveryPeer,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnComplete {
    NotifyParent,
    None,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    Current,
    Queue,
    Start,
}
actions!(Deliver {
    Receipt { session_ref: String, request_key: String, #[serde(skip)] reconcile: bool },
    Session { settings: Option<crate::domain::turn_settings::TurnSettings>, session_ref: String, message: String, attachments: Option<Vec<InlineAttachment>>, mode: DeliveryMode, request_key: String, sender: Option<DeliveryPeer>, #[serde(default, skip_serializing_if = "Option::is_none")] expected_turn: Option<String> },
    ReplyTo { reply_to: String, message: String, mode: DeliveryMode, request_key: String },
    Envelope { settings: Option<crate::domain::turn_settings::TurnSettings>, target: DeliveryPeer, sender: DeliveryPeer, input_id: String, message: String, attachments: Option<Vec<InlineAttachment>> },
});
actions!(Resume { Resume { session_ref: String, request_key: String } });
actions!(Stop { Stop { session_ref: String, request_key: String, #[serde(default, skip_serializing_if = "Option::is_none")] expected_delivery_key: Option<String> } });
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Watch {
    Pin {
        list: Option<String>,
        target: Option<DeliveryPeer>,
        session_id: Option<String>,
        goal: String,
        note: Option<String>,
    },
    Unpin {
        list: Option<String>,
        target: DeliveryPeer,
    },
    List {
        scope: Option<String>,
        list: Option<String>,
    },
    Status {
        scope: Option<String>,
        list: Option<String>,
        stalled_minutes: Option<u32>,
    },
    MarkReported {
        scope: Option<String>,
        list: Option<String>,
        targets: Option<Vec<DeliveryPeer>>,
    },
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    Exact,
    Semantic,
    #[default]
    Hybrid,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IndexedSearch {
    pub query: String,
    pub project: Option<String>,
    pub harnesses: Option<Vec<String>>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub limit: Option<usize>,
    #[serde(default)]
    pub mode: SearchMode,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Search {
    Search {
        query: String,
        project_ref: Option<String>,
        cursor: Option<String>,
    },
    Indexed(IndexedSearch),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Common,
    Native,
    ClaudeProject,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportOptions {
    pub host_id: Option<String>,
    pub query: Option<String>,
    pub max_tokens: Option<usize>,
    #[serde(default)]
    pub inline: bool,
    #[serde(skip)]
    pub observation_only: bool,
    pub output_dir: Option<String>,
    pub document: Option<serde_json::Value>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Export {
    Export {
        #[serde(alias = "sessionId")]
        session_ref: String,
        #[serde(default = "native_format")]
        format: ExportFormat,
        #[serde(flatten)]
        options: ExportOptions,
    },
}
impl Request {
    /// Share native source access and its ACLs. The public export always archives.
    pub fn into_owner_read(self) -> Self {
        if let Self::Session(
            Session::WatchSnapshot { session_ref } | Session::Status { session_ref },
        ) = self
        {
            Self::Export(Export::Export {
                session_ref,
                format: ExportFormat::Native,
                options: ExportOptions {
                    observation_only: true,
                    ..Default::default()
                },
            })
        } else {
            self
        }
    }
}

fn native_format() -> ExportFormat {
    ExportFormat::Native
}

fn export_schema(mut schema: serde_json::Value) -> serde_json::Value {
    let branches = schema["oneOf"]
        .as_array_mut()
        .expect("tagged export schema");
    let mut addressed = branches[0].clone();
    let properties = addressed["properties"].as_object_mut().unwrap();
    properties.remove("action");
    let id = properties.remove("session_ref").unwrap();
    properties.insert("sessionId".into(), id);
    addressed["required"] = serde_json::json!(["sessionId"]);
    branches.push(addressed);
    schema
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProcessExecution {
    /// Start once through a configured authenticated executor; the deadline is immutable.
    RemoteStart {
        executor_ref: String,
        argv: Vec<String>,
        cwd: String,
        deadline_unix_ms: u64,
        stop_grace_ms: Option<u64>,
    },
    /// Start once on the configured execution node. A stable request key identifies the same job across retries and core restarts.
    Start {
        argv: Vec<String>,
        cwd: String,
        deadline_unix_ms: Option<u64>,
        stop_grace_ms: Option<u64>,
        /// Opt in to the installed local disk budget and terminal scratch lifecycle.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scratch: Option<crate::process::scratch::ScratchRequest>,
    },
    /// Observe an existing local process by birth and boot identity. Attachment cannot invent an exit code or ownership of an untracked process tree.
    Attach {
        pid: u32,
        boot_id: Option<String>,
        start_ticks: Option<u64>,
        deadline_unix_ms: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProcessLeaseExit {
    Release,
    Handback,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessLeaseBinding {
    pub resource_ref: ResourceRef,
    pub claim_id: String,
    pub revision: u64,
    pub ttl_seconds: u64,
    pub on_exit: ProcessLeaseExit,
    pub handback_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TimerTrigger {
    Delay { delay_ms: u64 },
    At { at: String },
    Slot { at_ms: u64, grace_ms: Option<u64> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowTrigger {
    pub webhook: Option<serde_json::Value>,
    pub cron: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<WorkflowResourceTrigger>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowResourceTrigger {
    pub target: String,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Workflow {
    Save {
        instance_ref: Option<String>,
        name: String,
        source: String,
        triggers: Option<Vec<WorkflowTrigger>>,
        expected_revision: Option<u64>,
    },
    List {
        instance_ref: Option<String>,
    },
    Get {
        instance_ref: Option<String>,
        name: String,
    },
    Run {
        instance_ref: Option<String>,
        name: String,
        args: serde_json::Value,
        limits: Option<WorkflowLimits>,
        /// Per-run leader session that answers child questions: {session_ref}
        /// or {instance?, model?, cwd?, prompt}; falls back to `export const leader`.
        leader: Option<serde_json::Value>,
        request_key: Option<String>,
    },
    Status {
        instance_ref: Option<String>,
        run_id: String,
    },
    Resume {
        instance_ref: Option<String>,
        run_id: String,
        source: Option<WorkflowResumeSource>,
        #[serde(default)]
        rerun: Vec<String>,
        reconciliation: Option<WorkflowExternalResolution>,
    },
    Answer {
        instance_ref: Option<String>,
        run_id: String,
        question_id: String,
        text: String,
    },
    Artifact {
        instance_ref: Option<String>,
        run_id: String,
        id: String,
    },
    Cancel {
        instance_ref: Option<String>,
        run_id: String,
    },
    Trigger {
        instance_ref: Option<String>,
        event: serde_json::Value,
    },
    Delete {
        instance_ref: Option<String>,
        name: String,
        revision: u64,
    },
    Revisions {
        instance_ref: Option<String>,
        name: String,
    },
    Runs {
        instance_ref: Option<String>,
        name: Option<String>,
        state: Option<String>,
        limit: Option<u64>,
    },
    Automations {
        instance_ref: Option<String>,
        name: Option<String>,
    },
    AutomationUpdate {
        instance_ref: Option<String>,
        automation_ref: String,
        revision: u64,
        enabled: bool,
    },
    StateList {
        instance_ref: Option<String>,
        name: String,
    },
    StateSet {
        instance_ref: Option<String>,
        name: String,
        key: String,
        value: serde_json::Value,
        #[serde(default)]
        secret: bool,
        metadata: Option<serde_json::Value>,
        revision: Option<u64>,
        request_key: Option<String>,
    },
    StateDelete {
        instance_ref: Option<String>,
        name: String,
        key: String,
        revision: u64,
    },
    Graph {
        instance_ref: Option<String>,
        name: Option<String>,
        run_id: Option<String>,
    },
    #[serde(skip)]
    #[schemars(skip)]
    VerifiedCodeRabbit {
        repository_id: u64,
        comment_id: u64,
        delivery: String,
        args: serde_json::Value,
    },
}

/// An authenticated operator attests the successful result of exactly one
/// previously committed external call, verified outside the workflow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowExternalResolution {
    pub key: String,
    pub revision: u64,
    pub call_hash: String,
    pub value: serde_json::Value,
    pub evidence: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowResumeSource {
    Same,
    Latest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowLimits {
    pub cpu_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Block {
    Save {
        instance_ref: Option<String>,
        name: String,
        source: String,
        signature: String,
    },
    List {
        instance_ref: Option<String>,
    },
    Get {
        instance_ref: Option<String>,
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WaitKind {
    Process {
        execution: ProcessExecution,
    },
    Session {
        session_ref: String,
    },
    Timer { delay_ms: u64 },
    Slot { at_ms: u64, grace_ms: Option<u64> },
    Cron { expression: String, timezone: String },
    File {
        path: String,
    },
    Url {
        url: String,
    },
    WorkflowRun {
        run_id: String,
    },
    Webhook {
        source: String,
        event: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Wait {
    Register {
        session_ref: String,
        request_key: String,
        kind: WaitKind,
        wake_message: String,
    },
    /// Hold this call until a session's turn or a workflow run ends and return
    /// its outcome. Tasks-capable clients run it in the background and wake
    /// the caller; others should keep timeout_ms short.
    Await {
        target: AwaitKind,
        #[serde(default, deserialize_with = "crate::mcp::lax_int::lax_int")]
        timeout_ms: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AwaitKind {
    Session {
        session_ref: String,
    },
    WorkflowRun {
        run_id: String,
        instance_ref: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AutomationRule {
    /// A one-shot wait; its due time is captured only on the first admission.
    Timer {
        trigger: TimerTrigger,
        wake_message: String,
    },
    /// Observe a local filesystem path; this one-shot wait completes when the
    /// observed metadata revision differs from the revision captured at admission.
    FileObservation {
        path: String,
        wake_message: String,
    },
    /// Poll an HTTP endpoint once per owner tick; a transport error arms a
    /// bounded retry and any response completes the wait with durable evidence.
    UrlObservation {
        url: String,
        wake_message: String,
    },
    /// Complete when the stored workflow run reaches a terminal state.
    WorkflowRunCompletion {
        run_id: String,
        wake_message: String,
    },
    /// Admission stores the next fire time captured from the exact schedule;
    /// a late tick delivers at most the missed wake once.
    CronSchedule {
        expression: String,
        timezone: String,
        wake_message: String,
    },
    /// Armed before dispatch, completed only by an admitted event with the
    /// exact durable webhook token.
    WebhookEvent {
        source: String,
        event: Option<String>,
        token: String,
        wake_message: String,
    },
    /// Capture and wait for the exact current native turn of each canonical session.
    SessionCompletion {
        dependencies: Vec<String>,
        wake_message: String,
    },
    Schedule {
        expression: String,
        timezone: String,
    },
    Autopilot {
        instructions: String,
    },
    ChildCompletion {
        child_ref: String,
        wake_message: String,
    },
    /// Register a durable process wait and lease delegation. After armed admission end the turn; the ordinary-code supervisor renews claims and resumes this exact session on terminal evidence.
    ProcessCompletion {
        execution: ProcessExecution,
        #[serde(default)]
        bindings: Vec<ProcessLeaseBinding>,
        wake_message: String,
    },
}
actions!(Automation {
    List { session_ref: Option<String>, cursor: Option<String> },
    WaitStatus { harness: String, native_session_id: String, node_ref: Option<String> },
    Get { rule_ref: String },
    Create { session_ref: String, rule: AutomationRule, request_key: String },
    Reconcile { rule_ref: String, child_ref: String, event_id: String },
    ReconcileProcess { rule_ref: String },
    CancelExecution { rule_ref: String, request_key: String },
    Update { rule_ref: String, revision: u64, rule: AutomationRule },
    Pause { rule_ref: String, revision: u64 },
    Delete { rule_ref: String, revision: u64 },
});

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Declaration {
    Set {
        worktree: String,
        scope: String,
        purpose: String,
        expires_at: String,
    },
    Remove {
        declaration_ref: String,
    },
}
actions!(Resource {
    Acquire { resource_ref: ResourceRef, holder: String, ttl: Option<u64> },
    Heartbeat { resource_ref: ResourceRef, holder: String },
    LeaseRelease { resource_ref: ResourceRef, holder: String },
    Status { resource_ref: ResourceRef },
    Cancel { resource_ref: ResourceRef, queue_id: String },
    List { scope: Option<ResourceScope>, kind: Option<ResourceKind>, cursor: Option<String> },
    Get { resource_ref: ResourceRef },
    Register { resource_ref: ResourceRef, scope: ResourceScope, kind: ResourceKind, external_ref: String, authority_ref: String, attachment: Option<Attachment> },
    Update { resource_ref: ResourceRef, revision: u64, scope: ResourceScope, kind: ResourceKind, external_ref: String, attachment: Option<Attachment> },
    Claim { resource_ref: ResourceRef, purpose: String, request_key: String, expires_at: Option<String> },
    Renew { resource_ref: ResourceRef, claim_id: String, expires_at: String },
    Release { resource_ref: ResourceRef, claim_id: String },
    Declare { resource_ref: ResourceRef, declaration: Declaration },
    Bind { execution_ref: String, binding: ProcessLeaseBinding },
});

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SettingTarget {
    Node { node_ref: String },
    Instance { instance_ref: String },
    Session { session_ref: String },
}
actions!(Configure {
    SetSession { session_ref: String, settings: crate::domain::turn_settings::TurnSettings },
    Get { target: SettingTarget, key: String },
    Set { target: SettingTarget, key: String, value: serde_json::Value, revision: u64 },
});
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    Allow,
    Deny,
}
actions!(Permission {
    Get { permission_ref: String },
    Respond { permission_ref: String, decision: PermissionDecision, request_key: String },
});
actions!(HumanRequest {
    Create { session_ref: String, question: String, request_key: String, kind: Option<crate::application::human_request::Kind>, incident_ref: Option<String> },
    Get { session_ref: String, request_id: String, include_answer: Option<bool> },
    Resolve { session_ref: String, request_id: String, resolution_ref: String },
    ResolveInteractive { session_ref: String, request_id: String, resolution_ref: Option<String> },
});

// Coordination lives in the owner binary, so these mirrors keep its public
// MCP schemas typed without making the catalog depend on private store types.
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
enum CoordinationScope {
    Global,
    Workspace,
}
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
enum CoordinationNoteKind {
    Working,
    Avoid,
    Handoff,
    Info,
    Question,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct CoordinationNoteCreate {
    scope: Option<CoordinationScope>,
    host_id: Option<String>,
    cwd: Option<String>,
    path: Option<String>,
    author_session_id: String,
    kind: CoordinationNoteKind,
    message: String,
    author_harness: Option<String>,
    paths: Option<Vec<String>>,
    ttl_seconds: Option<u64>,
    request_key: Option<String>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct CoordinationNoteList {
    scope: Option<CoordinationScope>,
    host_id: Option<String>,
    cwd: Option<String>,
    path: Option<String>,
    author_session_id: Option<String>,
    include_closed: Option<bool>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct CoordinationNoteGet {
    note_id: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct CoordinationNoteEdit {
    note_id: String,
    author_session_id: String,
    kind: Option<CoordinationNoteKind>,
    message: Option<String>,
    paths: Option<Vec<String>>,
    ttl_seconds: Option<u64>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct CoordinationOwnershipRead {
    question_id: Option<String>,
    reader_session_id: String,
    scope: Option<CoordinationScope>,
    host_id: Option<String>,
    cwd: Option<String>,
    path: Option<String>,
    author_session_id: Option<String>,
    include_closed: Option<bool>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct CoordinationOwnershipClaim {
    question_id: String,
    reader_session_id: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct CoordinationOwnershipAnswer {
    question_id: String,
    answerer_session_id: String,
    answer: String,
    close: Option<bool>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct CoordinationReaction {
    project: String,
    harness: String,
    session_id: String,
    message_id: String,
    ack: Option<CoordinationAck>,
}
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct CoordinationAck {
    actor: String,
    reaction: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct CoordinationSource {
    harness: String,
    session_id: String,
    cwd: String,
}
#[derive(JsonSchema)]
#[serde(untagged)]
#[allow(dead_code)]
enum HumanMessagesArgs {
    Source(CoordinationSource),
    Envelope { envelope: String },
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct ProjectDigestPresence {
    project: String,
    quiet_ms: u64,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct ProjectDigestQueue {
    project: String,
    id: String,
    text: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct ProjectDigestFlush {
    project: String,
    batch_id: String,
    send: Option<bool>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct ProjectMemoryRead {
    project: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct ProjectMemoryWrite {
    project: String,
    if_match: u64,
    text: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct WorkerList {
    project: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct WorkerUpdate {
    project: String,
    harness: String,
    session_id: String,
    state: String,
    prs: Option<Vec<String>>,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct WorkerIdentity {
    project: String,
    harness: String,
    session_id: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct ProjectIntegrationStatus {
    cwd: String,
}
#[derive(JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)]
struct ProjectIntegrationInventory {
    cwd: String,
    target: Option<String>,
}

fn coordination_schema(name: &str) -> Option<serde_json::Value> {
    Some(match name {
        "coordination_note_create" => {
            serde_json::to_value(schemars::schema_for!(CoordinationNoteCreate)).ok()?
        }
        "coordination_note_list" => {
            serde_json::to_value(schemars::schema_for!(CoordinationNoteList)).ok()?
        }
        "coordination_note_get" => {
            serde_json::to_value(schemars::schema_for!(CoordinationNoteGet)).ok()?
        }
        "coordination_note_update" | "coordination_note_delete" => {
            serde_json::to_value(schemars::schema_for!(CoordinationNoteEdit)).ok()?
        }
        "coordination_ownership_read" => {
            serde_json::to_value(schemars::schema_for!(CoordinationOwnershipRead)).ok()?
        }
        "coordination_ownership_claim" => {
            serde_json::to_value(schemars::schema_for!(CoordinationOwnershipClaim)).ok()?
        }
        "coordination_ownership_answer" => {
            serde_json::to_value(schemars::schema_for!(CoordinationOwnershipAnswer)).ok()?
        }
        "message_reaction" => {
            serde_json::to_value(schemars::schema_for!(CoordinationReaction)).ok()?
        }
        "human_messages" => serde_json::to_value(schemars::schema_for!(HumanMessagesArgs)).ok()?,
        "project_digest_presence" => {
            serde_json::to_value(schemars::schema_for!(ProjectDigestPresence)).ok()?
        }
        "project_digest_queue" => {
            serde_json::to_value(schemars::schema_for!(ProjectDigestQueue)).ok()?
        }
        "project_digest_flush" => {
            serde_json::to_value(schemars::schema_for!(ProjectDigestFlush)).ok()?
        }
        "project_memory_read" => {
            serde_json::to_value(schemars::schema_for!(ProjectMemoryRead)).ok()?
        }
        "project_memory_write" => {
            serde_json::to_value(schemars::schema_for!(ProjectMemoryWrite)).ok()?
        }
        "worker_list" => serde_json::to_value(schemars::schema_for!(WorkerList)).ok()?,
        "worker_update" => serde_json::to_value(schemars::schema_for!(WorkerUpdate)).ok()?,
        "worker_resolve" | "worker_reopen" => {
            serde_json::to_value(schemars::schema_for!(WorkerIdentity)).ok()?
        }
        "project_integration_status" => {
            serde_json::to_value(schemars::schema_for!(ProjectIntegrationStatus)).ok()?
        }
        "project_integration_inventory" => {
            serde_json::to_value(schemars::schema_for!(ProjectIntegrationInventory)).ok()?
        }
        _ => return None,
    })
}

fn flat_schema(row: &Flat) -> serde_json::Value {
    if row.name == "deliver_envelope" {
        return serde_json::to_value(schemars::schema_for!(DeliveryEnvelope))
            .expect("schema serializes");
    }
    if let Some(mut schema) = legacy_schema(row.tool) {
        crate::mcp::lax_int::widen_integers(&mut schema);
        return row
            .action
            .map_or(schema.clone(), |action| variant_schema(schema, action));
    }
    coordination_schema(row.name).expect("flat coordination schema exists")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    fn parses<T: DeserializeOwned>(value: Value) -> bool {
        serde_json::from_value::<T>(value).is_ok()
    }

    fn sample_from_schema(schema: &Value, root: &Value) -> Value {
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            let target = root
                .pointer(reference.strip_prefix("#").unwrap_or(reference))
                .unwrap_or_else(|| panic!("missing schema reference {reference}"));
            return sample_from_schema(target, root);
        }
        if let Some(value) = schema.get("const") {
            return value.clone();
        }
        if let Some(values) = schema.get("enum").and_then(Value::as_array)
            && let Some(value) = values.iter().find(|value| !value.is_null())
        {
            return value.clone();
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(branches) = schema.get(key).and_then(Value::as_array) {
                for branch in branches {
                    let value = sample_from_schema(branch, root);
                    if !value.is_null() || branches.len() == 1 {
                        return value;
                    }
                }
            }
        }
        if schema.get("type").and_then(Value::as_str) == Some("object")
            || schema.get("properties").is_some()
        {
            let mut value = serde_json::Map::new();
            if let Some(required) = schema.get("required").and_then(Value::as_array) {
                for name in required.iter().filter_map(Value::as_str) {
                    let property = schema
                        .get("properties")
                        .and_then(|properties| properties.get(name))
                        .unwrap_or_else(|| panic!("missing schema property {name}"));
                    value.insert(name.to_owned(), sample_from_schema(property, root));
                }
            }
            return Value::Object(value);
        }
        match schema.get("type").and_then(Value::as_str) {
            Some("array") => {
                if schema
                    .get("minItems")
                    .and_then(Value::as_u64)
                    .is_some_and(|minimum| minimum > 0)
                {
                    let item = schema
                        .get("items")
                        .map(|items| sample_from_schema(items, root))
                        .unwrap_or(Value::Null);
                    Value::Array(vec![item])
                } else {
                    Value::Array(Vec::new())
                }
            }
            Some("boolean") => Value::Bool(false),
            Some("integer") | Some("number") => Value::from(1),
            Some("string") => Value::String("sample".into()),
            Some("null") => Value::Null,
            _ => Value::Object(serde_json::Map::new()),
        }
    }

    fn sample_arguments(tool: &ToolDefinition) -> Value {
        sample_from_schema(&tool.input_schema, &tool.input_schema)
    }

    fn source_files(path: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                source_files(&path, files);
            } else if matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("rs" | "ts" | "py" | "mjs" | "js")
            ) {
                files.push(path);
            }
        }
    }

    #[test]
    fn catalog_has_unique_names_and_no_legacy_workspace() {
        let names: std::collections::HashSet<_> = TOOL_NAMES.iter().collect();
        assert_eq!(names.len(), TOOL_NAMES.len());
        assert_eq!(names.len(), discovery().len());
        assert!(names.contains(&"resource_list"));
        assert!(!names.contains(&"workspace"));
    }

    #[test]
    fn claude_project_export_is_in_the_native_tool_contract() {
        let tool = discovery()
            .into_iter()
            .find(|tool| tool.name == "session_export")
            .expect("session_export tool");
        let arguments = json!({
            "session_ref": "claude-web",
            "format": "claude_project",
            "outputDir": "/tmp/claude-export",
            "document": {
                "coordinator": {"id": "coordinator"},
                "projects": []
            }
        });
        assert!(
            jsonschema::validator_for(&tool.input_schema)
                .expect("valid tool schema")
                .is_valid(&arguments),
            "{:#}",
            tool.input_schema
        );
    }

    #[test]
    fn public_catalog_uses_flat_workflow_accounts_and_session_operations() {
        let names: std::collections::HashSet<_> = TOOL_NAMES.iter().copied().collect();
        assert!(names.contains("workflow_block_list"));
        assert!(names.contains("account_list"));
        assert!(!names.contains("block"));
        assert!(!names.contains("session_queue"));
        assert!(!names.contains("launch_codex_cloud"));
        assert!(!names.contains("list_codex_cloud_accounts"));

        assert!(dispatch("account_list", json!({})).is_ok());
        assert!(
            dispatch(
                "session_create_cloud",
                json!({
                    "prompt":"p", "name":"n",
                    "sender":{"hostId":"h","harness":"claude","nativeSessionId":"s"}
                })
            )
            .is_ok()
        );
        assert!(
            dispatch(
                "session_queue_get",
                json!({
                    "hostId":"h", "harness":"zcode", "sessionId":"s"
                })
            )
            .is_ok()
        );
        assert!(
            dispatch(
                "session_queue_resume",
                json!({
                    "hostId":"h", "harness":"zcode", "sessionId":"s",
                    "inputId":"k", "expectedRevision":2
                })
            )
            .is_ok()
        );
    }

    #[test]
    fn session_search_flat_tools_are_read_only_and_default_to_bounded_reads() {
        let tools = discovery();
        for name in ["session_search", "session_last_assistant"] {
            let tool = tools
                .iter()
                .find(|tool| tool.name == name)
                .expect("flat tool");
            assert!(tool.read_only_hint);
            assert!(tool.input_schema["properties"].get("action").is_none());
        }
        let read = dispatch(
            "session_search",
            json!({"session_ref":"s","query":"needle"}),
        )
        .unwrap();
        assert_eq!(read.access, Access::Read);
        let Request::Session(session) = read.request else {
            panic!("session request");
        };
        assert_eq!(
            serde_json::to_value(session).unwrap(),
            json!({"action":"search","session_ref":"s","query":"needle","limit":5,"around":1})
        );
        let read = dispatch("session_last_assistant", json!({"session_ref":"s"})).unwrap();
        assert_eq!(read.access, Access::Read);
        let Request::Session(session) = read.request else {
            panic!("session request");
        };
        assert_eq!(
            serde_json::to_value(session).unwrap(),
            json!({"action":"last_assistant","session_ref":"s"})
        );
    }

    #[test]
    fn session_search_flat_tools_validate_limits_and_reject_extra_history_fields() {
        for args in [
            json!({"session_ref":"s","query":"x","limit":0}),
            json!({"session_ref":"s","query":"x","limit":21}),
            json!({"session_ref":"s","query":"x","around":4}),
            json!({"session_ref":"s","query":"x","around":-1}),
            json!({"session_ref":"s","query":"x","cursor":"all"}),
            json!({"session_ref":"s","query":"x","action":"messages"}),
        ] {
            assert!(dispatch("session_search", args).is_err());
        }
        let read = dispatch(
            "session_search",
            json!({"session_ref":"s","query":"x","limit":"20","around":"0"}),
        )
        .unwrap();
        assert_eq!(read.access, Access::Read);
        assert!(
            dispatch(
                "session_last_assistant",
                json!({"session_ref":"s","limit":200})
            )
            .is_err()
        );
    }

    #[test]
    fn discovery_and_dispatch_agree_on_flat_rows() {
        assert_eq!(TOOL_NAMES.len(), FLAT.len());
        assert_eq!(discovery().len(), FLAT.len());
        for row in FLAT {
            let tool = discovery()
                .into_iter()
                .find(|tool| tool.name == row.name)
                .unwrap();
            assert_eq!(tool.input_schema["type"], "object", "{}", row.name);
            assert!(tool.input_schema.get("action").is_none(), "{}", row.name);
            assert!(tool.input_schema.get("oneOf").is_none(), "{}", row.name);
            assert_eq!(tool.read_only_hint, row.read_only, "{}", row.name);
        }
        let cases = [
            ("discover_nodes", json!({}), Access::Read),
            (
                "session_queue_get",
                json!({"hostId":"n","harness":"zcode","sessionId":"s"}),
                Access::Read,
            ),
            (
                "session_queue_resume",
                json!({"hostId":"n","harness":"zcode","sessionId":"s","inputId":"k","expectedRevision":2}),
                Access::Mutate,
            ),
            (
                "deliver_receipt",
                json!({"session_ref":"s","request_key":"k"}),
                Access::Read,
            ),
            (
                "workflow_run",
                json!({"name":"n","args":{}}),
                Access::Mutate,
            ),
            (
                "wait_await",
                json!({"target":{"kind":"session","session_ref":"s"}}),
                Access::Read,
            ),
            ("resource_status", json!({"resource_ref":"r"}), Access::Read),
            (
                "config_get",
                json!({"target":{"type":"node","node_ref":"n"},"key":"k"}),
                Access::Read,
            ),
            (
                "human_request_get",
                json!({"session_ref":"s","request_id":"id"}),
                Access::Read,
            ),
            ("project_memory_read", json!({"project":"p"}), Access::Read),
            (
                "worker_update",
                json!({"project":"p","harness":"codex","sessionId":"s","state":"working"}),
                Access::Mutate,
            ),
        ];
        for (name, args, access) in cases {
            let dispatched = dispatch(name, args.clone()).unwrap();
            assert_eq!(dispatched.access, access, "{name}");
            let row = flat(name).unwrap();
            let mut legacy = args;
            if let Some(action) = row.action {
                legacy["action"] = json!(action);
            }
            let legacy = dispatch(row.tool, legacy).unwrap();
            assert_eq!(dispatched.request, legacy.request, "{name}");
            assert!(dispatch(name, json!({"action":"wrong"})).is_err(), "{name}");
        }
    }

    #[test]
    fn flat_catalog_covers_declared_actions_and_coordination_schemas() {
        for &(tool, action, access) in CATALOG_ACTIONS {
            let rows: Vec<_> = FLAT
                .iter()
                .filter(|row| {
                    row.tool == tool
                        && (row.action == Some(action)
                            || row.name == tool
                                && row.action.is_none()
                                && matches!(tool, "job_list" | "job_get" | "job_cancel"))
                })
                .collect();
            assert_eq!(
                rows.len(),
                1,
                "missing or duplicate flat row for {tool}.{action}"
            );
            assert_eq!(rows[0].read_only, access == Access::Read, "{tool}.{action}");
        }
        for row in FLAT {
            if let Some(action) = row.action
                && legacy_schema(row.tool).is_some()
            {
                assert_eq!(
                    action_access(row.tool, action),
                    Some(if row.read_only {
                        Access::Read
                    } else {
                        Access::Mutate
                    }),
                    "flat row is not declared by its legacy action: {}",
                    row.name
                );
            } else if legacy_schema(row.tool).is_none() {
                assert!(
                    coordination_schema(row.name).is_some(),
                    "missing coordination schema for {}",
                    row.name
                );
            }
        }
    }

    #[test]
    fn coordination_operations_have_one_typed_flat_row_and_safe_hints() {
        for name in [
            "coordination_note_create",
            "coordination_note_list",
            "coordination_note_get",
            "coordination_note_update",
            "coordination_note_delete",
            "coordination_ownership_read",
            "coordination_ownership_claim",
            "coordination_ownership_answer",
            "message_reaction",
            "human_messages",
            "project_digest_presence",
            "project_digest_queue",
            "project_digest_flush",
            "project_memory_read",
            "project_memory_write",
            "worker_list",
            "worker_update",
            "worker_resolve",
            "worker_reopen",
            "project_integration_status",
            "project_integration_inventory",
        ] {
            assert_eq!(
                FLAT.iter().filter(|row| row.name == name).count(),
                1,
                "{name}"
            );
            assert!(coordination_schema(name).is_some(), "{name}");
        }
        assert!(!flat("message_reaction").unwrap().read_only);
        assert!(!flat("coordination_ownership_read").unwrap().read_only);
        assert_eq!(
            dispatch(
                "coordination_ownership_read",
                json!({"reader_session_id":"session:reader"})
            )
            .unwrap()
            .access,
            Access::Mutate
        );
        assert!(coordination_is_read(
            "message_reaction",
            &json!({"project":"p","harness":"h","sessionId":"s","messageId":"m"})
        ));
        assert!(!coordination_is_read(
            "message_reaction",
            &json!({"project":"p","harness":"h","sessionId":"s","messageId":"m","ack":{"actor":"a","reaction":"ok"}})
        ));
    }

    #[test]
    fn every_flat_row_dispatches_like_its_legacy_route() {
        let tools = discovery();
        for row in FLAT {
            let tool = tools
                .iter()
                .find(|tool| tool.name == row.name)
                .unwrap_or_else(|| panic!("missing discovery row {}", row.name));
            let args = sample_arguments(tool);
            let validator = jsonschema::validator_for(&tool.input_schema).unwrap();
            assert!(
                validator.is_valid(&args),
                "invalid sample for {}: {args}",
                row.name
            );
            let flat = dispatch(row.name, args.clone())
                .unwrap_or_else(|error| panic!("flat dispatch failed for {}: {error:?}", row.name));
            let mut legacy_args = args;
            if let Some(action) = row.action {
                legacy_args["action"] = Value::String(action.into());
            }
            let legacy = dispatch(row.tool, legacy_args).unwrap_or_else(|error| {
                panic!("legacy dispatch failed for {}: {error:?}", row.name)
            });
            assert_eq!(
                flat.request, legacy.request,
                "request mismatch for {}",
                row.name
            );
            assert_eq!(
                flat.access, legacy.access,
                "access mismatch for {}",
                row.name
            );
            assert!(
                dispatch(row.name, json!({"action":"caller-supplied"})).is_err(),
                "flat tool accepted action for {}",
                row.name
            );
        }
    }

    #[test]
    fn workflow_resume_and_artifact_dispatch_with_expected_access() {
        let resume = dispatch(
            "workflow_resume",
            json!({"run_id":"run","source":"same","rerun":[]}),
        )
        .unwrap();
        assert_eq!(resume.access, Access::Mutate);
        assert!(matches!(
            resume.request,
            Request::Workflow(Workflow::Resume { .. })
        ));
        let artifact =
            dispatch("workflow_artifact", json!({"run_id":"run","id":"report"})).unwrap();
        assert_eq!(artifact.access, Access::Read);
        assert!(matches!(
            artifact.request,
            Request::Workflow(Workflow::Artifact { .. })
        ));
    }

    #[test]
    fn repository_call_sites_use_flat_tool_names() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        source_files(&root.join("src"), &mut files);
        source_files(&root.join("tests"), &mut files);
        source_files(&root.parent().unwrap().join("herder-http"), &mut files);
        source_files(&root.parent().unwrap().join("herder-compat"), &mut files);
        source_files(
            &root.parent().unwrap().parent().unwrap().join("deploy"),
            &mut files,
        );
        let markers = ["dispatch(\"", "CallToolRequestParams::new(\"", "herder(\""];
        for path in files {
            if path.ends_with("mcp/catalog.rs")
                // Rollback fixtures intentionally model the pre-flat catalog.
                || path.ends_with("process-leases-rollout-test.py")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for name in LEGACY_TOOL_NAMES {
                for marker in markers {
                    let needle = format!("{marker}{name}\"");
                    assert!(
                        !text.contains(&needle),
                        "legacy call site {needle} in {}",
                        path.display()
                    );
                }
                for needle in [
                    format!("\"name\":\"{name}\""),
                    format!("\"name\": \"{name}\""),
                    format!("'name':'{name}'"),
                    format!("Mcp-Name: {name}"),
                ] {
                    assert!(
                        !text.contains(&needle),
                        "legacy call site {needle} in {}",
                        path.display()
                    );
                }
            }
        }
    }

    #[test]
    fn discovery_excludes_legacy_names_and_keeps_their_dispatch_aliases() {
        let names: std::collections::HashSet<_> =
            discovery().into_iter().map(|tool| tool.name).collect();
        for name in LEGACY_TOOL_NAMES {
            assert!(
                !names.contains(name),
                "legacy name still advertised: {name}"
            );
        }
        let input = json!({"action":"nodes"});
        assert!(dispatch("discover", input.clone()).is_ok());
        assert_eq!(
            legacy_deprecation("discover", &input).unwrap()["use"],
            "discover_nodes"
        );
    }

    #[test]
    fn legacy_aliases_dispatch_with_deprecation_metadata() {
        let cases = [
            (
                "session_queue",
                json!({"action":"get","hostId":"n","harness":"zcode","sessionId":"s"}),
                "session_queue_get",
            ),
            (
                "session_queue_processing_get",
                json!({"hostId":"n","harness":"zcode","sessionId":"s"}),
                "session_queue_get",
            ),
            (
                "session_queue_processing_resume",
                json!({"hostId":"n","harness":"zcode","sessionId":"s","inputId":"i","expectedRevision":1}),
                "session_queue_resume",
            ),
            ("export", json!({"session_ref":"s"}), "session_export"),
            (
                "project_digest",
                json!({"action":"queue","project":"p","id":"i","text":"t"}),
                "project_digest_queue",
            ),
            (
                "agent_herder_search",
                json!({"query":"q"}),
                "search_transcripts",
            ),
        ];
        for (legacy, input, flat_name) in cases {
            let parsed = dispatch(legacy, input.clone())
                .unwrap_or_else(|error| panic!("{legacy} did not dispatch: {error:?}"));
            assert_eq!(
                legacy_deprecation(legacy, &input).unwrap()["use"],
                flat_name,
                "missing deprecation target for {legacy}"
            );
            assert_eq!(
                routed_tool(legacy),
                if legacy == "agent_herder_search" {
                    "search"
                } else {
                    routed_tool(flat_name)
                }
            );
            if legacy == "session_queue_processing_get" {
                assert_eq!(parsed.access, Access::Read);
            }
        }
    }

    #[test]
    fn legacy_indexed_search_with_mode_uses_transcripts_and_maps_project() {
        let input = json!({"action":"search","query":"q","mode":"hybrid","project_ref":"p"});
        let hint = legacy_deprecation("search", &input).unwrap();
        assert_eq!(hint["use"], "search_transcripts");
        assert_eq!(hint["argument_renames"]["project_ref"], "project");
        let parsed = dispatch("search", input).unwrap();
        match parsed.request {
            Request::Search(Search::Indexed(filters)) => {
                assert_eq!(filters.project.as_deref(), Some("p"));
            }
            other => panic!("unexpected search request: {other:?}"),
        }
        assert_eq!(
            legacy_deprecation("search", &json!({"action":"search","query":"q"})).unwrap()["use"],
            "search_sessions"
        );
    }

    #[test]
    fn cloud_fields_under_session_create_are_rejected_before_cloud_dispatch() {
        let input = json!({
            "name":"cloud-name",
            "prompt":"cloud prompt",
            "mode":"generic",
            "sender":{"hostId":"host","harness":"claude","nativeSessionId":"native"}
        });
        assert!(dispatch("session_create", input.clone()).is_err());
        assert!(matches!(
            dispatch("session_create_cloud", input),
            Ok(Dispatched {
                request: Request::Create(Create::Cloud { .. }),
                ..
            })
        ));
    }

    #[test]
    fn flat_to_legacy_adds_the_declared_action() {
        let (name, args) = flat_to_legacy(
            "session_create_cloud",
            json!({"prompt":"p","sender":{"hostId":"h"}}),
        )
        .unwrap();
        assert_eq!(name, "create");
        assert_eq!(args["action"], "cloud");
    }

    #[test]
    fn flat_search_sessions_rejects_indexed_compatibility_fields() {
        assert!(matches!(
            dispatch("search_sessions", json!({"query":"q", "mode":"hybrid"})),
            Err(DispatchError::InvalidInput(_))
        ));
    }

    #[test]
    fn ownership_claim_schema_requires_question_id() {
        let schema = coordination_schema("coordination_ownership_claim").unwrap();
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("questionId"))
        );
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(!validator.is_valid(&json!({"readerSessionId":"reader"})));
    }

    #[test]
    fn legacy_tool_names_are_removed_by_deadline() {
        let today = chrono::Utc::now().date_naive().to_string();
        // The same deadline removes aliases and their mixed-version retry path.
        for item in LEGACY_REMOVAL_ITEMS {
            assert!(
                today.as_str() <= LEGACY_TOOL_NAMES_REMOVE_AFTER,
                "delete {item} and its dispatch arm, see docs/plans/flat-mcp-tools.md"
            );
        }
    }

    #[test]
    fn independent_schema_validator_agrees_with_dispatch_on_nested_extra_fields() {
        let cases = [
            (
                "resource_list",
                json!({"scope":{"type":"global"}}),
                "/scope",
            ),
            (
                "resource_list",
                json!({"scope":{"type":"project","project_ref":"p"}}),
                "/scope",
            ),
            (
                "resource_list",
                json!({"scope":{"type":"node","node_ref":"n"}}),
                "/scope",
            ),
            ("resource_list", json!({"kind":{"type":"device"}}), "/kind"),
            (
                "resource_list",
                json!({"kind":{"type":"other","name":"x"}}),
                "/kind",
            ),
            (
                "resource_register",
                json!({"resource_ref":"r","scope":{"type":"global"},"kind":{"type":"device"},"external_ref":"e","authority_ref":"a","attachment":{"node_ref":"n","availability":"available","observed_at":"t"}}),
                "/attachment",
            ),
            (
                "resource_declare",
                json!({"resource_ref":"r","declaration":{"operation":"remove","declaration_ref":"d"}}),
                "/declaration",
            ),
            (
                "resource_declare",
                json!({"resource_ref":"r","declaration":{"operation":"set","worktree":"w","scope":"s","purpose":"p","expires_at":"t"}}),
                "/declaration",
            ),
            (
                "automation_create",
                json!({"session_ref":"s","rule":{"kind":"schedule","expression":"*","timezone":"UTC"},"request_key":"k"}),
                "/rule",
            ),
            (
                "automation_create",
                json!({"session_ref":"s","rule":{"kind":"autopilot","instructions":"i"},"request_key":"k"}),
                "/rule",
            ),
            (
                "config_get",
                json!({"target":{"type":"node","node_ref":"n"},"key":"k"}),
                "/target",
            ),
            (
                "config_get",
                json!({"target":{"type":"instance","instance_ref":"i"},"key":"k"}),
                "/target",
            ),
            (
                "config_get",
                json!({"target":{"type":"session","session_ref":"s"},"key":"k"}),
                "/target",
            ),
        ];
        let tools = discovery();
        for (name, mut value, pointer) in cases {
            let schema = &tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap()
                .input_schema;
            let validator = jsonschema::validator_for(schema).unwrap();
            assert!(
                validator.is_valid(&value),
                "schema rejected {name}: {value}"
            );
            assert!(
                dispatch(name, value.clone()).is_ok(),
                "dispatch rejected {name}: {value}"
            );
            value
                .pointer_mut(pointer)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("unexpected".into(), json!(true));
            assert!(
                !validator.is_valid(&value),
                "schema accepted {name}: {value}"
            );
            assert!(
                dispatch(name, value.clone()).is_err(),
                "dispatch accepted {name}: {value}"
            );
        }
    }
    #[test]
    fn discriminator_required_and_unknown_fields_rejected() {
        assert!(parses::<Discover>(
            json!({"action":"models","instance_ref":"i"})
        ));
        assert!(!parses::<Discover>(json!({"instance_ref":"i"})));
        assert!(!parses::<Discover>(
            json!({"action":"models","instance_ref":"i","extra":true})
        ));
        assert!(!parses::<Session>(json!({"action":"context","self":"s"})));
        assert!(!parses::<Deliver>(
            json!({"action":"session","session_ref":"s","message":"m","mode":"implicit","request_key":"k"})
        ));
    }

    #[test]
    fn workflow_owner_scope_is_accepted_for_routing() {
        assert!(parses::<Workflow>(json!({
            "action":"save",
            "instance_ref":"codex-local",
            "name":"smoke",
            "source":"globalThis.main = async function main() { return true; }"
        })));
        assert!(parses::<Workflow>(json!({
            "action":"run",
            "instance_ref":"codex-local",
            "name":"smoke",
            "args":{}
        })));
        assert!(parses::<Workflow>(json!({
            "action":"status",
            "instance_ref":"codex-local",
            "run_id":"run"
        })));
    }
    #[test]
    fn workflow_catalog_and_jobs_accept_explicit_instance() {
        let list = json!({"action":"list","instance_ref":"codex-local"});
        assert!(parses::<Workflow>(list.clone()));
        assert!(parses::<Block>(list));
        assert!(parses::<JobList>(json!({"instance_ref":"codex-local"})));
        let get = json!({"jobId":"job-1","instance_ref":"codex-local"});
        assert!(parses::<JobGet>(get.clone()));
        assert!(parses::<JobCancel>(get));
    }

    #[test]
    fn resource_actions_have_separate_strict_shapes() {
        assert!(parses::<Resource>(
            json!({"action":"get","resource_ref":"r"})
        ));
        assert!(!parses::<Resource>(
            json!({"action":"get","resource_ref":"r","claim_id":"c"})
        ));
        assert!(!parses::<Resource>(
            json!({"action":"claim","resource_ref":"r","purpose":"work"})
        ));
        assert!(parses::<Resource>(
            json!({"action":"declare","resource_ref":"r","declaration":{"operation":"set","worktree":"/w","scope":"src","purpose":"work","expires_at":"later"}})
        ));
        assert!(!parses::<Resource>(
            json!({"action":"declare","resource_ref":"r","declaration":{"operation":"remove","declaration_ref":"d","purpose":"x"}})
        ));
    }
    #[test]
    fn typed_nested_rules_and_cas_are_enforced() {
        assert!(parses::<Automation>(
            json!({"action":"create","session_ref":"s","rule":{"kind":"schedule","expression":"* * * * *","timezone":"UTC"},"request_key":"k"})
        ));
        assert!(!parses::<Automation>(
            json!({"action":"create","session_ref":"s","rule":{"kind":"schedule","expression":"* * * * *","timezone":"UTC","instructions":"x"},"request_key":"k"})
        ));
        assert!(!parses::<Configure>(
            json!({"action":"set","target":{"type":"node","node_ref":"n"},"key":"k","value":true})
        ));
    }

    #[test]
    fn attachments_are_typed_on_create_session_delivery_and_public_envelope() {
        let peer = json!({"hostId":"node","harness":"chatgpt","nativeSessionId":"native"});
        let tools = discovery();
        for (tool, mut args) in [
            (
                "session_create",
                json!({"instance_ref":"i","prompt":"","request_key":"k"}),
            ),
            (
                "deliver_message",
                json!({"session_ref":"s","message":"","mode":"queue","request_key":"k"}),
            ),
            (
                "deliver_envelope",
                json!({"target":peer,"sender":peer,"inputId":"k","message":""}),
            ),
        ] {
            args["attachments"] =
                json!([{"name":"file","mime_type":"text/plain","data_base64":"YQ=="}]);
            let schema = &tools
                .iter()
                .find(|definition| definition.name == tool)
                .unwrap()
                .input_schema;
            let validator = jsonschema::validator_for(schema).unwrap();
            assert!(validator.is_valid(&args));
            assert_eq!(dispatch(tool, args.clone()).unwrap().access, Access::Mutate);
            args["attachments"][0]["path"] = json!("/local/file");
            assert!(!validator.is_valid(&args));
            assert!(dispatch(tool, args).is_err());
        }
    }

    #[test]
    fn exact_delivery_envelope_is_typed_and_uses_input_id_as_request_key() {
        let input = json!({
            "target": {"hostId":"roomhacker-server-100","harness":"opencode","nativeSessionId":"native-target"},
            "sender": {"hostId":"server-44","harness":"codex","nativeSessionId":"native-sender"},
            "inputId":"stable-input-1",
            "message":"bounded work delta"
        });
        let parsed = dispatch("deliver", input.clone()).expect("exact envelope dispatches");
        assert_eq!(parsed.access, Access::Mutate);
        match parsed.request {
            Request::Deliver(Deliver::Envelope {
                target,
                sender,
                input_id,
                message,
                attachments,
                ..
            }) => {
                assert_eq!(target.host_id, "roomhacker-server-100");
                assert_eq!(target.harness, "opencode");
                assert_eq!(target.native_session_id, "native-target");
                assert_eq!(sender.host_id, "server-44");
                assert_eq!(input_id, "stable-input-1");
                assert_eq!(message, "bounded work delta");
                assert!(attachments.is_none());
            }
            other => panic!("unexpected request: {other:?}"),
        }

        let schema = &discovery()
            .into_iter()
            .find(|tool| tool.name == "deliver_envelope")
            .unwrap()
            .input_schema;
        assert!(jsonschema::validator_for(schema).unwrap().is_valid(&input));
        assert!(matches!(
            dispatch(
                "deliver",
                json!({"target": input["target"], "sender": input["sender"], "inputId":"stable-input-1"})
            ),
            Err(DispatchError::InvalidInput(_))
        ));
    }

    #[test]
    fn flat_discovery_and_dispatch_use_one_tool_per_verb() {
        let tools = discovery();
        let node = tools
            .iter()
            .find(|tool| tool.name == "discover_nodes")
            .expect("flat discover_nodes tool is advertised");
        assert_eq!(node.input_schema["type"], "object");
        assert!(node.input_schema.get("action").is_none());
        assert!(node.input_schema.get("oneOf").is_none());
        assert!(dispatch("discover_nodes", json!({})).is_ok());
        assert_eq!(
            dispatch("discover_nodes", json!({})).unwrap().request,
            dispatch("discover", json!({"action":"nodes"}))
                .unwrap()
                .request
        );
        assert!(dispatch("discover_nodes", json!({"action":"nodes"})).is_err());
        assert!(tools.iter().all(|tool| tool.name != "discover"));
    }
}

#[cfg(test)]
mod await_dispatch_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn await_is_a_read_with_session_and_workflow_targets() {
        let session = dispatch("wait", json!({"action":"await","target":{"kind":"session","session_ref":"session:a"},"timeout_ms":1000})).unwrap();
        assert_eq!(session.access, Access::Read);
        assert!(matches!(
            session.request,
            Request::Wait(Wait::Await {
                target: AwaitKind::Session { .. },
                timeout_ms: Some(1000)
            })
        ));
        let run = dispatch(
            "wait",
            json!({"action":"await","target":{"kind":"workflow_run","run_id":"r"}}),
        )
        .unwrap();
        assert!(matches!(
            run.request,
            Request::Wait(Wait::Await {
                target: AwaitKind::WorkflowRun { .. },
                timeout_ms: None
            })
        ));
    }
}
