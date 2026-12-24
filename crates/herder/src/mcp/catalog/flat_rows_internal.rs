use super::*;

/// Calls of herder's own machinery (web panel, hooks, peers, rollout). They work
/// by name but are not in `tools/list`: an agent has no use for them.
pub(super) const FLAT_ROWS_INTERNAL: &[Flat] = &[
    Flat {
        name: "session_watch_snapshot",
        tool: "session",
        action: Some("watch_snapshot"),
        description: "Read the owner snapshot used for session watch decisions.",
        read_only: true,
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
        name: "session_create_named",
        tool: "create",
        action: Some("named"),
        description: "Create a named session in an owner workspace.",
        read_only: false,
    },
    Flat {
        name: "deliver_envelope",
        tool: "deliver",
        action: None,
        description: "Deliver an attributed cross-host envelope using inputId as its idempotency key.",
        read_only: false,
    },
    Flat {
        name: "automation_wait_status",
        tool: "automation",
        action: Some("wait_status"),
        description: "Read the status of an automation wait route.",
        read_only: true,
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
        name: "workflow_trigger",
        tool: "workflow",
        action: Some("trigger"),
        description: "Trigger saved workflows from an event.",
        read_only: false,
    },
    Flat {
        name: "workflow_graph",
        tool: "workflow",
        action: Some("graph"),
        description: "Read a derived inspection graph for a definition or execution.",
        read_only: true,
    },
];
