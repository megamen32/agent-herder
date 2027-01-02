use super::*;

catalog! {
    "discover" => Discover(Discover) { read: ["nodes", "instances", "models", "projects", "model_quotas", "extensions"], mutate: ["set_extension"] },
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
    "resource" => Resource(Resource) { read: ["list", "get", "status"], mutate: ["register", "update", "claim", "renew", "release", "declare", "bind", "acquire", "command", "heartbeat", "lease_release", "cancel"] },
    "configure" => Configure(Configure) { read: ["get"], mutate: ["set","set_session"] },
    "permission" => Permission(Permission) { read: ["get"], mutate: ["respond"] },
    "accounts" => Accounts(Accounts) { read: ["list"], mutate: [] },
    "human_request" => HumanRequest(HumanRequest) { read: ["get"], mutate: ["create", "resolve", "resolve_interactive"] },
    "job_list" => JobList(JobList) { read: ["list"], mutate: [] },
    "job_get" => JobGet(JobGet) { read: ["get"], mutate: [] },
    "job_cancel" => JobCancel(JobCancel) { read: [], mutate: ["cancel"] },
}
actions!(Discover {
    ModelQuotas {
        /// Name of one account, such as `maha`: answers what ran on it. An unknown name is answered with the known ones.
        account: Option<String>,
        /// Start of that period: `reset` (the account's weekly reset, default), `today`, `36h`, `3d` (up to 15 days) or an RFC 3339 time.
        since: Option<String>,
    },
    Nodes {},
    Instances { node_ref: Option<String> },
    Models {
        instance_ref: Option<String>,
        /// Search all model IDs by case-insensitive substring.
        name: Option<String>,
        /// Include routed models outside the native catalog.
        include_all: Option<bool>,
        /// Page size (default 20, maximum 100).
        limit: Option<usize>,
        /// Opaque next_cursor string from the previous page with the same filters.
        cursor: Option<String>,
    },
    Projects { instance_ref: Option<String> },
    Extensions {
        instance_ref: String,
        /// Read only the hook installation and approval inventory for the configured profile.
        hook_inventory: Option<bool>,
        /// Only MCP servers or only skills; both when omitted.
        kind: Option<ExtensionKind>,
        /// Absolute project directory on the instance's host; omitted: what is attached globally.
        project: Option<String>,
    },
    SetExtension {
        instance_ref: Option<String>,
        change: ExtensionAction,
        kind: ExtensionKind,
        /// Name of the MCP server or skill inside the harness.
        name: Option<String>,
        /// One to 256 names switched in the same adapter read/write cycle; can replace name.
        names: Option<Vec<String>>,
        /// Absolute project directory on the instance's host; omitted: attach globally.
        project: Option<String>,
        /// The MCP server to add: `url` for a remote one or `command` for a local one.
        server: Option<McpServer>,
        /// Full text of SKILL.md for a skill to add, with `name` and `description` in its header.
        content: Option<String>,
        /// Add: replace an entry of the same name. Remove: also a skill that other harnesses read.
        force: Option<bool>,
    },
});
actions!(Sessions {
    // Read metadata from the owner's fixed Codex profile. Thread IDs are descriptive.
    Inventory {
        node_ref: String, instance_ref: String, cwd: Option<String>, cursor: Option<String>,
        limit: Option<u32>, updated_since_ms: Option<i64>, archived: Option<bool>,
    },
    List {
        project_ref: Option<String>, node_ref: Option<String>, instance_ref: Option<String>, cursor: Option<String>, scope: Option<String>, archived: Option<bool>, parent: Option<String>,
        #[serde(skip)] panel_snapshot: bool,
        /// Internal owner sweep only: one bounded recent-activity page, never
        /// accepted as public MCP metadata.
        #[serde(skip)] main_session_recent: bool,
        /// Include job costs for today (1) or seven UTC calendar days (7).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_days: Option<u8>,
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
