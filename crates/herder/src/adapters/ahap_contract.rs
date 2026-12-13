//! Wire contract shared by AHAP adapters and the MCP bridge.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
mod wire;
pub use wire::*;

// Describe what senders emit, not the wider set tolerated by Serde readers.
fn schema<T: JsonSchema>() -> Value {
    let generator = schemars::generate::SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator();
    serde_json::json!(generator.into_root_schema_for::<T>())
}

/// Each schema is a separate JSON Schema resource; resolve its refs locally.
pub fn contract_document() -> Value {
    use serde_json::json;
    let methods: Object = METHODS.iter().map(|m| {
        let effect = match m.effect {
            Effect::Read => "read", Effect::Connection => "local", Effect::Mutation => "once",
        };
        (m.name.to_owned(), json!({"tool":m.tool,"required":m.requirement==Requirement::Required,
            "effect":effect,"retryable":may_retry(m.name),"params":m.params_schema(),"result":m.result_schema()}))
    }).collect();
    json!({"ahapVersion":Version::V01,"methods":methods,
        "initialize":{"params":schema::<InitializeParams>(),"result":schema::<InitializeResult>()},
        "shutdown":{"params":schema::<Empty>(),"result":schema::<()>()},
        "event":schema::<HarnessEvent>(),"error":schema::<RpcError>(),
        "errorCodes":{"parse":error_code::PARSE,"invalidRequest":error_code::INVALID_REQUEST,
            "unsupported":error_code::METHOD_NOT_FOUND,"invalidParams":error_code::INVALID_PARAMS,
            "internal":error_code::INTERNAL,"adapter":error_code::ADAPTER,"frameTooLarge":error_code::FRAME_TOO_LARGE}})
}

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
    ($(($name:literal,$tool:literal,$req:ident,$effect:ident,$params:ty,$result:ty)),* $(,)?) => {
        pub const METHODS: &[MethodSpec] = &[$(MethodSpec { name: $name, tool: $tool,
            requirement: Requirement::$req, effect: Effect::$effect, params: stringify!($params), result: stringify!($result) }),*];
        impl MethodSpec {
            pub fn params_schema(&self) -> Value {
                match self.name { $($name => schema::<$params>(),)* _ => Value::Bool(false) }
            }
            pub fn result_schema(&self) -> Value {
                match self.name { $($name => schema::<$result>(),)* _ => Value::Bool(false) }
            }
        }
    };
}
methods![
    ("init", "ahap_init", Required, Connection, Empty, ()),
    ("isReady", "ahap_is_ready", Optional, Read, Empty, bool),
    (
        "getExecutionProfile",
        "ahap_get_execution_profile",
        Optional,
        Read,
        Empty, Profile
    ),
    (
        "readCompletionState",
        "ahap_read_completion_state",
        Optional,
        Read,
        Id, Option<CodexTurnState>
    ),
    (
        "validateTurnModel",
        "ahap_validate_turn_model",
        Optional,
        Read,
        Model, ()
    ),
    (
        "listSessions",
        "ahap_list_sessions",
        Required,
        Read,
        ListSessions, Vec<AgentSession>
    ),
    (
        "listActiveSessions",
        "ahap_list_active_sessions",
        Optional,
        Read,
        Empty, Vec<AgentSession>
    ),
    (
        "getSessionSnapshotReceipt",
        "ahap_get_session_snapshot_receipt",
        Optional,
        Read,
        Empty, SessionSnapshotReceipt
    ),
    (
        "findNamedSessions",
        "ahap_find_named_sessions",
        Optional,
        Read,
        FindNamed, Vec<AgentSession>
    ),
    (
        "getSession",
        "ahap_get_session",
        Required,
        Read,
        GetSession, Option<AgentSession>
    ),
    (
        "getNativeWorkspaceDirectory",
        "ahap_get_native_workspace_directory",
        Optional,
        Read,
        Id, Option<NativeWorkspaceDirectory>
    ),
    (
        "getParent",
        "ahap_get_parent",
        Optional,
        Read,
        Id, Option<AgentSession>
    ),
    (
        "listChildren",
        "ahap_list_children",
        Optional,
        Read,
        Id, Vec<AgentSession>
    ),
    (
        "getCoordinationActiveTurnId",
        "ahap_get_coordination_active_turn_id",
        Optional,
        Read,
        Id, Option<String>
    ),
    (
        "getCoordinationMessageAdmission",
        "ahap_get_coordination_message_admission",
        Optional,
        Read,
        CoordinationAdmission, MessageAdmissionResult
    ),
    (
        "getMessageAdmission",
        "ahap_get_message_admission",
        Optional,
        Read,
        Admission, MessageAdmissionResult
    ),
    (
        "getPermissionState",
        "ahap_get_permission_state",
        Optional,
        Read,
        Id, Option<HarnessPermissionState>
    ),
    (
        "getSessionSettings",
        "ahap_get_session_settings",
        Optional,
        Read,
        Id, NativeSessionSettings
    ),
    (
        "getServiceTier",
        "ahap_get_service_tier",
        Optional,
        Read,
        Id, SessionServiceTierState
    ),
    (
        "getTranscript",
        "ahap_get_transcript",
        Optional,
        Read,
        Id, Option<String>
    ),
    (
        "getRawTranscript",
        "ahap_get_raw_transcript",
        Optional,
        Read,
        Id, Option<RawTranscriptExport>
    ),
    (
        "getCodexHistoryPage",
        "ahap_get_codex_history_page",
        Optional,
        Read,
        History, Option<CodexHistoryPage>
    ),
    (
        "getSessionMessages",
        "ahap_get_messages",
        Optional,
        Read,
        Messages, Option<Vec<SessionMessageView>>
    ),
    (
        "getSessionMessagesPage",
        "ahap_get_session_messages_page",
        Optional,
        Read,
        MessagePage, Option<SessionMessageHistoryPage>
    ),
    (
        "getFirstUserMessage",
        "ahap_get_first_user_message",
        Optional,
        Read,
        Id, Option<SessionMessageView>
    ),
    (
        "getNativeMessageLinkage",
        "ahap_get_native_message_linkage",
        Optional,
        Read,
        Id, Option<NativeMessageLinkage>
    ),
    (
        "readModelCatalog",
        "ahap_read_model_catalog",
        Optional,
        Read,
        Catalog, ModelObservation
    ),
    (
        "listModels",
        "ahap_list_models",
        Optional,
        Read,
        Empty, Vec<String>
    ),
    (
        "invalidateHistory",
        "ahap_invalidate_history",
        Optional,
        Mutation,
        Id, ()
    ),
    (
        "createSession",
        "ahap_create_session",
        Optional,
        Mutation,
        Create, AgentSession
    ),
    (
        "renameSession",
        "ahap_rename_session",
        Optional,
        Mutation,
        Rename, SessionRenameOutcome
    ),
    (
        "sendMessage",
        "ahap_send_message",
        Required,
        Mutation,
        Send, SendMessageResult
    ),
    (
        "sendActiveMessage",
        "ahap_send_active_message",
        Optional,
        Mutation,
        Active, ControlResult
    ),
    (
        "stopSession",
        "ahap_stop_session",
        Required,
        Mutation,
        Stop, ControlResult
    ),
    (
        "cancelTurn",
        "ahap_cancel_turn",
        Optional,
        Mutation,
        Cancel, CancelResult
    ),
    (
        "stopTurn",
        "ahap_stop_turn",
        Optional,
        Mutation,
        Id, ControlResult
    ),
    (
        "detach",
        "ahap_detach",
        Optional,
        Mutation,
        Id, ControlResult
    ),
    (
        "terminate",
        "ahap_terminate",
        Optional,
        Mutation,
        Id, ControlResult
    ),
    (
        "archiveSession",
        "ahap_archive_session",
        Optional,
        Mutation,
        Id, ControlResult
    ),
    (
        "unarchiveSession",
        "ahap_unarchive_session",
        Optional,
        Mutation,
        Id, ControlResult
    ),
    (
        "compactSession",
        "ahap_compact_session",
        Optional,
        Mutation,
        Compact, ControlResult
    ),
    (
        "recover",
        "ahap_recover",
        Optional,
        Mutation,
        Recover, ControlResult
    ),
    (
        "forkSession",
        "ahap_fork_session",
        Optional,
        Mutation,
        Recover, ControlResult
    ),
    (
        "resumeSession",
        "ahap_resume_session",
        Optional,
        Mutation,
        Id, ResumeResult
    ),
    (
        "respondPermission",
        "ahap_respond_permission",
        Required,
        Mutation,
        RespondPermission, ControlResult
    ),
    (
        "setPermissions",
        "ahap_set_permissions",
        Required,
        Mutation,
        SetPermissions, ControlResult
    ),
    (
        "setServiceTier",
        "ahap_set_service_tier",
        Optional,
        Mutation,
        SetTier, SessionServiceTierResult
    ),
    (
        "changeModel",
        "ahap_change_model",
        Optional,
        Mutation,
        ChangeModel, ControlResult
    ),
    (
        "setSessionPinned",
        "ahap_set_session_pinned",
        Optional,
        Mutation,
        Pin, ControlResult
    ),
    (
        "subscribeEvents",
        "ahap_subscribe_events",
        Optional,
        Connection,
        Empty, ()
    ),
    (
        "pollEvents",
        "ahap_poll_events",
        Optional,
        Mutation,
        Empty, EventBatch
    ),
    (
        "listProjects",
        "ahap_list_projects",
        Optional,
        Read,
        Empty, Vec<Project>
    ),
    (
        "createSessionWithOptions",
        "ahap_create_session_with_options",
        Optional,
        Mutation,
        Create, AgentSession
    ),
    (
        "getQueuedContinuationState",
        "ahap_get_queued_continuation_state",
        Optional,
        Read,
        Id, Option<AgentSession>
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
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
    pub status: Option<AgentStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_state: Option<CodexTurnState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Object>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventBatch {
    pub events: Vec<HarnessEvent>,
    pub dropped: u64,
}

/// Legacy untyped bag for callers migrating to the per-method DTOs.
/// Do not use this permissive type to validate requests.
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PermissionResponse {
    Allow,
    Deny,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ServiceTier {
    Normal,
    Fast,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_contract_has_standalone_schemas() {
        let doc = contract_document();
        assert_eq!(doc["ahapVersion"], "0.1");
        assert_eq!(doc["methods"].as_object().unwrap().len(), METHODS.len());
        assert_eq!(doc["methods"]["sendMessage"]["effect"], "once");
        assert_eq!(doc["methods"]["getSession"]["required"], true);
        assert_eq!(doc["methods"]["pollEvents"]["retryable"], false);
        for names in [json!(["init", "init"]), json!([""])] {
            assert!(serde_json::from_value::<Capabilities>(json!({"methods":names})).is_err());
        }
        assert!(jsonschema::is_valid(
            &doc["initialize"]["result"],
            &json!({"harness":"x","capabilities":{"methods":["init"]}})
        ));
        assert!(!jsonschema::is_valid(
            &doc["initialize"]["result"],
            &json!({"harness":"x","capabilities":{"methods":["init","init"]}})
        ));
        assert!(!jsonschema::is_valid(
            &doc["event"],
            &json!({"kind":"turn.started","harness":"x","status":"bogus"})
        ));
        for queue in [true, false] {
            let params = json!({"id":"s","options":{"message":"hi","inputId":"k","queue":queue,"steer":true}});
            assert_eq!(
                serde_json::from_value::<Active>(params.clone()).is_ok(),
                !queue
            );
            assert_eq!(
                jsonschema::is_valid(&doc["methods"]["sendActiveMessage"]["params"], &params),
                !queue
            );
        }
    }
    use serde_json::json;
    #[test]
    fn schemas_cover_both_sides_and_reject_bad_payloads() {
        for spec in METHODS {
            for schema in [spec.params_schema(), spec.result_schema()] {
                jsonschema::validator_for(&schema).unwrap();
            }
        }
        for (name, good, bad) in [
            (
                "getSession",
                json!({"id":"s"}),
                json!({"id":"s","options":null}),
            ),
            (
                "sendActiveMessage",
                json!({"id":"s","options":{"message":"m","inputId":"k"}}),
                json!({"id":"s","options":{"message":"m"}}),
            ),
            (
                "respondPermission",
                json!({"id":"s","permissionId":"p","response":"deny"}),
                json!({"id":"s","permissionId":"p","response":"yes"}),
            ),
            (
                "getCodexHistoryPage",
                json!({"id":"s","limit":1}),
                json!({"id":"s"}),
            ),
        ] {
            let schema = by_name(name).unwrap().params_schema();
            assert!(jsonschema::is_valid(&schema, &good));
            assert!(!jsonschema::is_valid(&schema, &bad));
        }
        let result = by_name("getSession").unwrap().result_schema();
        assert!(jsonschema::is_valid(&result, &Value::Null));
        assert!(!jsonschema::is_valid(&result, &json!({"id":"s"})));
        let caps = json!({"methods":["init"],"deliveryModes":["start"],"controlCapabilities":{"resume":false},"future":42});
        assert_eq!(
            serde_json::to_value(serde_json::from_value::<Capabilities>(caps.clone()).unwrap())
                .unwrap(),
            caps
        );
        assert!(serde_json::from_value::<InitializeParams>(
            json!({"ahapVersion":"0.2","harness":"x"})
        )
        .is_err());
    }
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
        assert!(serde_json::from_value::<HarnessEvent>(
            serde_json::json!({"kind":"bad","harness":"codex"})
        )
        .is_err());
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
