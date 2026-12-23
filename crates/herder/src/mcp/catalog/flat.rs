use super::*;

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
pub(super) const LEGACY_REMOVAL_ITEMS: &[&str] = &[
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
    "mailbox_read",
    "mailbox_post",
    "mailbox_list",
    "mailbox_join",
    "mailbox_share",
    "mailbox_invite",
    "goal_set",
    "goal_list",
];

const EMPTY_FLAT: Flat = Flat { name: "", tool: "", action: None, description: "", read_only: false };

/// Joins the discovery table halves at compile time; the result is the same slice of rows.
pub(super) const fn concat_flat<const N: usize>(parts: &[&[Flat]]) -> [Flat; N] {
    let mut out = [EMPTY_FLAT; N];
    let mut at = 0;
    let mut part = 0;
    while part < parts.len() {
        let rows = parts[part];
        let mut row = 0;
        while row < rows.len() {
            out[at] = rows[row];
            at += 1;
            row += 1;
        }
        part += 1;
    }
    assert!(at == N);
    out
}

pub const FLAT: &[Flat] = &concat_flat::<{ FLAT_ROWS_A.len() + FLAT_ROWS_B.len() }>(&[FLAT_ROWS_A, FLAT_ROWS_B]);
