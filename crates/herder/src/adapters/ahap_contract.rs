//! Wire contract shared by AHAP adapters and the MCP bridge.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Requirement {
    Required,
    Optional,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Read,
    Connection,
    Mutation,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MethodSpec {
    pub name: &'static str,
    pub tool: &'static str,
    pub requirement: Requirement,
    pub effect: Effect,
    pub params: &'static str,
    pub result: &'static str,
}
macro_rules! methods {
    ($(($name:literal,$tool:literal,$req:ident,$effect:ident,$params:literal,$result:literal)),* $(,)?) => {
        pub const METHODS: &[MethodSpec] = &[$(MethodSpec { name: $name, tool: $tool,
            requirement: Requirement::$req, effect: Effect::$effect, params: $params, result: $result }),*];
    };
}
methods![
    ("init", "ahap_init", Required, Connection, "{}", "null"),
    ("isReady", "ahap_is_ready", Optional, Read, "{}", "boolean"),
    (
        "getExecutionProfile",
        "ahap_get_execution_profile",
        Optional,
        Read,
        "{}",
        "Record<string,string>"
    ),
    (
        "readCompletionState",
        "ahap_read_completion_state",
        Optional,
        Read,
        "{id}",
        "CodexTurnState|null"
    ),
    (
        "validateTurnModel",
        "ahap_validate_turn_model",
        Optional,
        Read,
        "{model}",
        "null"
    ),
    (
        "listSessions",
        "ahap_list_sessions",
        Required,
        Read,
        "{options?}",
        "AgentSession[]"
    ),
    (
        "listActiveSessions",
        "ahap_list_active_sessions",
        Optional,
        Read,
        "{}",
        "AgentSession[]"
    ),
    (
        "getSessionSnapshotReceipt",
        "ahap_get_session_snapshot_receipt",
        Optional,
        Read,
        "{}",
        "SessionSnapshotReceipt"
    ),
    (
        "findNamedSessions",
        "ahap_find_named_sessions",
        Optional,
        Read,
        "{name,cwd}",
        "AgentSession[]"
    ),
    (
        "getSession",
        "ahap_get_session",
        Required,
        Read,
        "{id,options?}",
        "AgentSession|null"
    ),
    (
        "getNativeWorkspaceDirectory",
        "ahap_get_native_workspace_directory",
        Optional,
        Read,
        "{id}",
        "NativeWorkspaceDirectory|null"
    ),
    (
        "getParent",
        "ahap_get_parent",
        Optional,
        Read,
        "{id}",
        "AgentSession|null"
    ),
    (
        "listChildren",
        "ahap_list_children",
        Optional,
        Read,
        "{id}",
        "AgentSession[]"
    ),
    (
        "getCoordinationActiveTurnId",
        "ahap_get_coordination_active_turn_id",
        Optional,
        Read,
        "{id}",
        "string|null"
    ),
    (
        "getCoordinationMessageAdmission",
        "ahap_get_coordination_message_admission",
        Optional,
        Read,
        "{id,inputId}",
        "MessageAdmissionResult"
    ),
    (
        "getMessageAdmission",
        "ahap_get_message_admission",
        Optional,
        Read,
        "{id,inputId,cwd?}",
        "MessageAdmissionResult"
    ),
    (
        "getPermissionState",
        "ahap_get_permission_state",
        Optional,
        Read,
        "{id}",
        "HarnessPermissionState|null"
    ),
    (
        "getSessionSettings",
        "ahap_get_session_settings",
        Optional,
        Read,
        "{id}",
        "NativeSessionSettings"
    ),
    (
        "getServiceTier",
        "ahap_get_service_tier",
        Optional,
        Read,
        "{id}",
        "SessionServiceTierState"
    ),
    (
        "getTranscript",
        "ahap_get_transcript",
        Optional,
        Read,
        "{id}",
        "string|null"
    ),
    (
        "getRawTranscript",
        "ahap_get_raw_transcript",
        Optional,
        Read,
        "{id}",
        "RawTranscriptExport|null"
    ),
    (
        "getCodexHistoryPage",
        "ahap_get_codex_history_page",
        Optional,
        Read,
        "{id,limit,cursor?}",
        "CodexHistoryPage|null"
    ),
    (
        "getSessionMessages",
        "ahap_get_messages",
        Optional,
        Read,
        "{id,limit?}",
        "SessionMessageView[]|null"
    ),
    (
        "getSessionMessagesPage",
        "ahap_get_session_messages_page",
        Optional,
        Read,
        "{id,limit?}",
        "SessionMessageHistoryPage|null"
    ),
    (
        "getFirstUserMessage",
        "ahap_get_first_user_message",
        Optional,
        Read,
        "{id}",
        "SessionMessageView|null"
    ),
    (
        "getNativeMessageLinkage",
        "ahap_get_native_message_linkage",
        Optional,
        Read,
        "{id}",
        "NativeMessageLinkage|null"
    ),
    (
        "readModelCatalog",
        "ahap_read_model_catalog",
        Optional,
        Read,
        "{forceRefresh?}",
        "ModelObservation"
    ),
    (
        "listModels",
        "ahap_list_models",
        Optional,
        Read,
        "{}",
        "string[]"
    ),
    (
        "invalidateHistory",
        "ahap_invalidate_history",
        Optional,
        Mutation,
        "{id}",
        "null"
    ),
    (
        "createSession",
        "ahap_create_session",
        Optional,
        Mutation,
        "{options}",
        "AgentSession"
    ),
    (
        "renameSession",
        "ahap_rename_session",
        Optional,
        Mutation,
        "{id,options}",
        "SessionRenameOutcome"
    ),
    (
        "sendMessage",
        "ahap_send_message",
        Required,
        Mutation,
        "{id,options}",
        "SendMessageResult"
    ),
    (
        "sendActiveMessage",
        "ahap_send_active_message",
        Optional,
        Mutation,
        "{id,options}",
        "ControlResult"
    ),
    (
        "stopSession",
        "ahap_stop_session",
        Required,
        Mutation,
        "{id,inputId?}",
        "ControlResult"
    ),
    (
        "cancelTurn",
        "ahap_cancel_turn",
        Optional,
        Mutation,
        "{id,inputId?}",
        "ControlResult"
    ),
    (
        "stopTurn",
        "ahap_stop_turn",
        Optional,
        Mutation,
        "{id}",
        "ControlResult"
    ),
    (
        "detach",
        "ahap_detach",
        Optional,
        Mutation,
        "{id}",
        "ControlResult"
    ),
    (
        "terminate",
        "ahap_terminate",
        Optional,
        Mutation,
        "{id}",
        "ControlResult"
    ),
    (
        "archiveSession",
        "ahap_archive_session",
        Optional,
        Mutation,
        "{id}",
        "ControlResult"
    ),
    (
        "unarchiveSession",
        "ahap_unarchive_session",
        Optional,
        Mutation,
        "{id}",
        "ControlResult"
    ),
    (
        "compactSession",
        "ahap_compact_session",
        Optional,
        Mutation,
        "{id,options}",
        "ControlResult"
    ),
    (
        "recover",
        "ahap_recover",
        Optional,
        Mutation,
        "{id,message?}",
        "ControlResult"
    ),
    (
        "forkSession",
        "ahap_fork_session",
        Optional,
        Mutation,
        "{id,message?}",
        "ControlResult"
    ),
    (
        "resumeSession",
        "ahap_resume_session",
        Optional,
        Mutation,
        "{id}",
        "ResumeResult"
    ),
    (
        "respondPermission",
        "ahap_respond_permission",
        Required,
        Mutation,
        "{id,permissionId,response,remember?}",
        "ControlResult"
    ),
    (
        "setPermissions",
        "ahap_set_permissions",
        Required,
        Mutation,
        "{id,options}",
        "ControlResult"
    ),
    (
        "setServiceTier",
        "ahap_set_service_tier",
        Optional,
        Mutation,
        "{id,tier}",
        "SessionServiceTierResult"
    ),
    (
        "changeModel",
        "ahap_change_model",
        Optional,
        Mutation,
        "{id,model}",
        "ControlResult"
    ),
    (
        "setSessionPinned",
        "ahap_set_session_pinned",
        Optional,
        Mutation,
        "{id,pinned}",
        "ControlResult"
    ),
    (
        "subscribeEvents",
        "ahap_subscribe_events",
        Optional,
        Connection,
        "{}",
        "null"
    ),
    (
        "pollEvents",
        "ahap_poll_events",
        Optional,
        Mutation,
        "{}",
        "EventBatch"
    ),
    (
        "listProjects",
        "ahap_list_projects",
        Optional,
        Read,
        "{}",
        "Project[]"
    ),
    (
        "createSessionWithOptions",
        "ahap_create_session_with_options",
        Optional,
        Mutation,
        "{options}",
        "AgentSession"
    ),
    (
        "getQueuedContinuationState",
        "ahap_get_queued_continuation_state",
        Optional,
        Read,
        "{id}",
        "AgentSession|null"
    ),
];

pub fn by_name(name: &str) -> Option<&'static MethodSpec> {
    METHODS.iter().find(|m| m.name == name)
}
pub fn by_tool(tool: &str) -> Option<&'static MethodSpec> {
    METHODS.iter().find(|m| m.tool == tool)
}
pub fn may_retry(name: &str) -> bool {
    matches!(
        by_name(name),
        Some(MethodSpec {
            effect: Effect::Read,
            ..
        })
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventKind {
    #[serde(rename = "session.created")]
    SessionCreated,
    #[serde(rename = "session.updated")]
    SessionUpdated,
    #[serde(rename = "session.deleted")]
    SessionDeleted,
    #[serde(rename = "turn.started")]
    TurnStarted,
    #[serde(rename = "turn.completed")]
    TurnCompleted,
    #[serde(rename = "turn.failed")]
    TurnFailed,
    #[serde(rename = "message.updated")]
    MessageUpdated,
    #[serde(rename = "permission.requested")]
    PermissionRequested,
    #[serde(rename = "permission.resolved")]
    PermissionResolved,
    #[serde(rename = "model.changed")]
    ModelChanged,
    #[serde(rename = "process.connected")]
    ProcessConnected,
    #[serde(rename = "process.disconnected")]
    ProcessDisconnected,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessEvent {
    pub kind: EventKind,
    pub harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_state: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventBatch {
    pub events: Vec<HarnessEvent>,
    pub dropped: u64,
}

/// Standard outer wire parameters. `options` contains the named DTO from the
/// method table; absent optional fields are omitted rather than serialized null.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Params {
    #[serde(skip_serializing_if = "Option::is_none", alias = "sessionId")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<PermissionResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remember: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<ServiceTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force_refresh: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Value>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionResponse {
    Allow,
    Deny,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceTier {
    Normal,
    Fast,
}

/// Common control reply; additional provider receipts are preserved verbatim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(flatten)]
    pub extra: std::collections::BTreeMap<String, Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    #[test]
    fn table_matches_spec_and_is_unique() {
        let doc = include_str!("../../../../docs/external-adapter-protocol.md");
        let table = doc
            .split("## Methods (HarnessAdapter)")
            .nth(1)
            .unwrap()
            .split("## Events")
            .next()
            .unwrap();
        let names: HashSet<_> = table
            .lines()
            .filter_map(|l| l.strip_prefix("| `")?.split('`').next())
            .collect();
        assert_eq!(names.len(), METHODS.len());
        assert_eq!(
            METHODS.iter().map(|m| m.name).collect::<HashSet<_>>(),
            names
        );
        assert_eq!(
            METHODS.iter().map(|m| m.tool).collect::<HashSet<_>>().len(),
            METHODS.len()
        );
        for m in METHODS {
            assert_eq!(by_name(m.name), Some(m));
            assert_eq!(by_tool(m.tool), Some(m));
            assert_eq!(may_retry(m.name), m.effect == Effect::Read);
        }
        assert!(!may_retry("unknown"));
    }
    #[test]
    fn event_roundtrip() {
        let value = serde_json::json!({"kind":"permission.requested","harness":"codex","sessionId":"s","permissionId":"p"});
        let parsed: HarnessEvent = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(parsed.kind, EventKind::PermissionRequested);
        assert_eq!(serde_json::to_value(parsed).unwrap(), value);
        assert!(
            serde_json::from_value::<HarnessEvent>(
                serde_json::json!({"kind":"bad","harness":"codex"})
            )
            .is_err()
        );
    }
    #[test]
    fn params_and_results_roundtrip() {
        let wire =
            serde_json::json!({"id":"s","permissionId":"p","response":"allow","remember":false});
        let params: Params = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(params).unwrap(), wire);
        assert!(serde_json::from_value::<Params>(serde_json::json!({"response":"maybe"})).is_err());
        let wire = serde_json::json!({"ok":false,"nonRetryable":true});
        let result: ControlResult = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(result).unwrap(), wire);
    }
}
