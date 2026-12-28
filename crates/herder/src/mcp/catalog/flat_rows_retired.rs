use super::*;

/// Tools on their way out: gone from `tools/list`, still answering by name with
/// a `deprecated` field until the date in `RETIRED`.
pub(super) const FLAT_ROWS_RETIRED: &[Flat] = &[
    Flat {
        name: "session_recent",
        tool: "session",
        action: Some("recent"),
        description: "Read recent turns for a session.",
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
        name: "deliver_reply",
        tool: "deliver",
        action: Some("reply_to"),
        description: "Deliver a reply to the session named by a reply reference.",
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
    Flat {
        name: "resource_list",
        tool: "resource",
        action: Some("list"),
        description: "List registered resources in a scope.",
        read_only: true,
    },
    Flat {
        name: "resource_declare",
        tool: "resource",
        action: Some("declare"),
        description: "Set or remove an advisory resource declaration.",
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
        name: "resource_cancel",
        tool: "resource",
        action: Some("cancel"),
        description: "Cancel a queued FIFO resource request.",
        read_only: false,
    },
];

pub struct Retired {
    pub names: &'static [&'static str],
    pub replaced_by: &'static str,
    /// Last day the names still answer. `scripts/check_remove_after.py` turns pull
    /// requests red from the next day: delete the group, its rows and its code then.
    pub remove_after: &'static str,
}

pub const RETIRED: &[Retired] = &[
    // The same transcript reader answered both.
    Retired {
        names: &["session_recent"],
        replaced_by: "session_messages",
        remove_after: "2027-03-24",
    },
    Retired {
        names: &["session_search"],
        replaced_by: "search_transcripts with session_ref",
        remove_after: "2027-03-24",
    },
    // Never had a handler.
    Retired {
        names: &["deliver_reply"],
        replaced_by: "deliver_message",
        remove_after: "2027-03-24",
    },
    // The SQLite coordination store behind these is not configured in production.
    Retired {
        names: &[
            "coordination_note_create",
            "coordination_note_list",
            "coordination_note_get",
            "coordination_note_update",
            "coordination_note_delete",
            "coordination_ownership_read",
            "coordination_ownership_claim",
            "coordination_ownership_answer",
            "message_reaction",
            "project_digest_presence",
            "project_digest_queue",
            "project_digest_flush",
        ],
        replaced_by: "mailbox_post and mailbox_read",
        remove_after: "2027-03-24",
    },
    Retired {
        names: &["human_messages"],
        replaced_by: "session_messages",
        remove_after: "2027-03-24",
    },
    Retired {
        names: &["worker_list", "worker_update", "worker_resolve", "worker_reopen"],
        replaced_by: "goal_list and goal_set",
        remove_after: "2027-03-24",
    },
    Retired {
        names: &["project_integration_status", "project_integration_inventory"],
        replaced_by: "git and GitHub in the project checkout",
        remove_after: "2027-03-24",
    },
    Retired {
        names: &["resource_list"],
        replaced_by: "resource_status without resource_ref",
        remove_after: "2027-03-27",
    },
    Retired {
        names: &["resource_declare", "resource_heartbeat"],
        replaced_by: "resource_acquire (asking again prolongs)",
        remove_after: "2027-03-27",
    },
    Retired {
        names: &["resource_cancel"],
        replaced_by: "resource_lease_release",
        remove_after: "2027-03-27",
    },
];

pub fn retired(name: &str) -> Option<&'static Retired> {
    RETIRED.iter().find(|group| group.names.contains(&name))
}
