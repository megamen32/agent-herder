use super::*;


#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AutomationRule {
    /// A one-shot wait; its due time is captured only on the first admission.
    Timer {
        trigger: TimerTrigger,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding: Option<WaitBinding>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding: Option<WaitBinding>,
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
    Acquire { resource_ref: ResourceRef, holder: String, ttl: Option<u64>, info: Option<crate::domain::lease_holder::HolderInfo>, until: Option<String> },
    /// Marks what a shell command changes as taken by `holder` while it runs.
    Command { command: String, host: String, folder: String, repo: Option<String>, holder: String, ttl: Option<u64> },
    Heartbeat { resource_ref: ResourceRef, holder: String },
    LeaseRelease { resource_ref: ResourceRef, holder: String, queue_id: Option<String> },
    Status { resource_ref: Option<ResourceRef> },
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
    // Internal authenticated panel listing only, not a public MCP operation.
    #[serde(skip)]
    #[schemars(skip)]
    ListForPanel { instance_ref: String, host_id: String, harness: String },
    /// Internal: deliver owner answers kept but not confirmed, apart from the list.
    #[serde(skip)]
    #[schemars(skip)]
    DeliverKeptForPanel { instance_ref: String, host_id: String, harness: String },
    #[serde(skip)]
    #[schemars(skip)]
    CodexListForPanel { instance_ref: String, host_id: String, harness: String },
    #[serde(skip)]
    #[schemars(skip)]
    CodexAnswerForPanel { instance_ref: String, host_id: String, harness: String,
        session_ref: String, native_session_id: String, id: String, answers: std::collections::BTreeMap<String,String> },

    #[serde(skip)]
    #[schemars(skip)]
    ClaudeListForPanel { instance_ref: String, host_id: String, harness: String },
    #[serde(skip)]
    #[schemars(skip)]
    ClaudeAnswerForPanel { instance_ref: String, host_id: String, harness: String,
        session_ref: String, native_session_id: String, id: String, answers: std::collections::BTreeMap<String,Vec<String>> },

    #[serde(skip)]
    #[schemars(skip)]
    AnswerForPanel { instance_ref: String, host_id: String, harness: String,
        session_ref: String, native_session_id: String, id: String, answers: Vec<String> },

    /// session_ref may be left out when herder knows the calling session.
    /// options: up to six, the advised one first; multi lets the owner press
    /// several; allow_free_text (default true) lets the owner type own text.
    Create { session_ref: Option<String>, question: String, request_key: String, kind: Option<crate::application::human_request::Kind>, incident_ref: Option<String>,
        options: Option<Vec<crate::application::human_request::ChoiceInput>>, multi: Option<bool>, allow_free_text: Option<bool> },
    Get { session_ref: String, request_id: String, include_answer: Option<bool> },
    Resolve { session_ref: String, request_id: String, resolution_ref: String },
    ResolveInteractive { session_ref: String, request_id: String, resolution_ref: Option<String> },
});
