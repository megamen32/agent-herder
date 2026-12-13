use super::*;
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitBinding {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub human_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub turns: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WaitKind {
    Scheduled {
        trigger: TimerTrigger,
        binding: Option<WaitBinding>,
    },
    Sessions {
        dependencies: Vec<String>,
        binding: Option<WaitBinding>,
    },
    Process {
        execution: ProcessExecution,
    },
    Session {
        session_ref: String,
    },
    Timer {
        delay_ms: u64,
    },
    Slot {
        at_ms: u64,
        grace_ms: Option<u64>,
    },
    Cron {
        expression: String,
        timezone: String,
    },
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
