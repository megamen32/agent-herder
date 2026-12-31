use super::*;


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

pub use workflows_core::store_model::{WorkflowResourceTrigger, WorkflowTrigger};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRunView {
    Summary,
    Verdict,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Workflow {
    Save {
        instance_ref: Option<String>,
        name: String,
        /// Omit together with `keep_days` to change only the kind of a saved workflow.
        source: Option<String>,
        triggers: Option<Vec<WorkflowTrigger>>,
        expected_revision: Option<u64>,
        /// 0 = permanent; 1..=365 = temporary, archived after that many unused days.
        /// Omitted: an existing workflow keeps its kind; a new one is permanent with triggers, else 14 days.
        keep_days: Option<u64>,
    },
    List {
        instance_ref: Option<String>,
        /// true lists only archived (expired temporary) workflows.
        archived: Option<bool>,
    },
    Get {
        instance_ref: Option<String>,
        name: String,
    },
    Run {
        instance_ref: Option<String>,
        name: String,
        #[serde(default)]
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
        /// Include only runs updated at or after this Unix time in milliseconds.
        updated_since_ms: Option<u64>,
        /// Include only runs updated at or before this Unix time in milliseconds.
        updated_until_ms: Option<u64>,
        /// Include only runs created at or after this Unix time in milliseconds.
        created_since_ms: Option<u64>,
        /// Order by creation rather than by last update.
        newest_by_creation: Option<bool>,
        /// Omitted: the regular run view; summary omits bodies and verdict adds only result.check.
        view: Option<WorkflowRunView>,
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
