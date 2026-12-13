#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_protocol_coverage() {
        let spec = include_str!("../../../../../docs/external-adapter-protocol.md");
        let rows = spec.split_once("## Methods (HarnessAdapter)").unwrap().1;
        let mut expected: Vec<_> = rows
            .split_once("## Events")
            .unwrap()
            .0
            .lines()
            .filter_map(|line| line.strip_prefix("| `")?.split_once('`').map(|p| p.0))
            .collect();
        let mut actual: Vec<_> = METHODS.iter().map(|&(_, rpc)| rpc).collect();
        expected.sort_unstable();
        actual.sort_unstable();
        assert!(!expected.is_empty());
        assert_eq!(actual, expected);
        assert_eq!(actual.iter().collect::<HashSet<_>>().len(), actual.len());
        for &(tool, rpc) in METHODS {
            assert_eq!(method(tool), Some(rpc));
            assert_eq!(tool_names(&[rpc.into()]), ["ahap_list_adapters", tool]);
        }
    }

    #[test]
    fn config_validation() {
        assert!(parse_config(r#"{"adapters":[]}"#).is_ok());
        assert!(parse_config(r#"{"adapters":[{"instance_id":"a","harness":"h","executable":"relative","cwd":"/"}]}"#).is_err());
        assert!(parse_config(r#"{"adapters":[{"instance_id":"a","harness":"h","executable":"/x","cwd":"/"},{"instance_id":"a","harness":"h","executable":"/x","cwd":"/"}]}"#).is_err());
    }

    #[test]
    fn calls_and_capabilities() {
        for (tool, operation) in [
            ("ahap_stop_turn", "stopTurn"),
            ("ahap_respond_permission", "respondPermission"),
            ("ahap_get_permission_state", "getPermissionState"),
            ("ahap_change_model", "changeModel"),
            ("ahap_list_active_sessions", "listActiveSessions"),
        ] {
            assert_eq!(method(tool), Some(operation));
            assert_eq!(
                tool_names(&[operation.into()]),
                vec!["ahap_list_adapters", tool]
            );
        }
        assert_eq!(method("ahap_get_messages"), Some("getSessionMessages"));
        assert_eq!(method("ahap_unknown"), None);
        let names = tool_names(&["getSessionMessages".into()]);
        assert_eq!(names, vec!["ahap_list_adapters", "ahap_get_messages"]);
        let (id, params) = call_args(&json!({"instance_id":"a","id":"s","limit":3})).unwrap();
        assert_eq!(id, "a");
        assert_eq!(params, json!({"id":"s","limit":3}));
        assert!(call_args(&json!({})).is_err());
    }

    #[test]
    fn tool_results() {
        assert_eq!(tool_result(Ok(json!({"ok":true})))["isError"], false);
        let result = tool_result(Err("OutcomeUnknown: do not retry".into()));
        assert_eq!(result["isError"], true);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("OutcomeUnknown")
        );
    }

    #[test]
    fn protocol_negotiation() {
        assert_eq!(protocol_version(Some("2024-11-05")), "2024-11-05");
        assert_eq!(protocol_version(Some("unknown")), "2025-03-26");
    }
}
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
};

pub fn protocol_version(requested: Option<&str>) -> &str {
    match requested {
        Some(version @ ("2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25")) => version,
        _ => "2025-03-26",
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub adapters: Vec<Adapter>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adapter {
    pub instance_id: String,
    pub harness: String,
    pub executable: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: PathBuf,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

pub fn parse_config(input: &str) -> Result<Config, String> {
    let config: Config = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let mut ids = HashSet::new();
    for a in &config.adapters {
        if a.instance_id.is_empty()
            || a.harness.is_empty()
            || !a.executable.is_absolute()
            || !a.cwd.is_absolute()
            || !ids.insert(&a.instance_id)
        {
            return Err("invalid adapter: instance IDs must be unique and nonempty; harness and absolute executable/cwd are required".into());
        }
    }
    Ok(config)
}

const METHODS: &[(&str, &str)] = &[
    ("ahap_init", "init"),
    ("ahap_is_ready", "isReady"),
    ("ahap_get_execution_profile", "getExecutionProfile"),
    ("ahap_read_completion_state", "readCompletionState"),
    ("ahap_validate_turn_model", "validateTurnModel"),
    (
        "ahap_get_session_snapshot_receipt",
        "getSessionSnapshotReceipt",
    ),
    ("ahap_find_named_sessions", "findNamedSessions"),
    (
        "ahap_get_native_workspace_directory",
        "getNativeWorkspaceDirectory",
    ),
    ("ahap_get_parent", "getParent"),
    ("ahap_list_children", "listChildren"),
    (
        "ahap_get_coordination_active_turn_id",
        "getCoordinationActiveTurnId",
    ),
    (
        "ahap_get_coordination_message_admission",
        "getCoordinationMessageAdmission",
    ),
    ("ahap_get_message_admission", "getMessageAdmission"),
    ("ahap_get_session_settings", "getSessionSettings"),
    ("ahap_get_service_tier", "getServiceTier"),
    ("ahap_get_transcript", "getTranscript"),
    ("ahap_get_raw_transcript", "getRawTranscript"),
    ("ahap_get_codex_history_page", "getCodexHistoryPage"),
    ("ahap_get_session_messages_page", "getSessionMessagesPage"),
    ("ahap_get_first_user_message", "getFirstUserMessage"),
    ("ahap_get_native_message_linkage", "getNativeMessageLinkage"),
    ("ahap_read_model_catalog", "readModelCatalog"),
    ("ahap_invalidate_history", "invalidateHistory"),
    ("ahap_rename_session", "renameSession"),
    ("ahap_send_active_message", "sendActiveMessage"),
    ("ahap_stop_session", "stopSession"),
    ("ahap_cancel_turn", "cancelTurn"),
    ("ahap_detach", "detach"),
    ("ahap_terminate", "terminate"),
    ("ahap_archive_session", "archiveSession"),
    ("ahap_unarchive_session", "unarchiveSession"),
    ("ahap_compact_session", "compactSession"),
    ("ahap_recover", "recover"),
    ("ahap_fork_session", "forkSession"),
    ("ahap_resume_session", "resumeSession"),
    ("ahap_set_permissions", "setPermissions"),
    ("ahap_set_service_tier", "setServiceTier"),
    ("ahap_set_session_pinned", "setSessionPinned"),
    ("ahap_subscribe_events", "subscribeEvents"),
    ("ahap_poll_events", "pollEvents"),
    ("ahap_list_projects", "listProjects"),
    (
        "ahap_create_session_with_options",
        "createSessionWithOptions",
    ),
    (
        "ahap_get_queued_continuation_state",
        "getQueuedContinuationState",
    ),
    ("ahap_list_sessions", "listSessions"),
    ("ahap_get_session", "getSession"),
    ("ahap_get_messages", "getSessionMessages"),
    ("ahap_send_message", "sendMessage"),
    ("ahap_stop_turn", "stopTurn"),
    ("ahap_create_session", "createSession"),
    ("ahap_list_models", "listModels"),
    ("ahap_respond_permission", "respondPermission"),
    ("ahap_get_permission_state", "getPermissionState"),
    ("ahap_change_model", "changeModel"),
    ("ahap_list_active_sessions", "listActiveSessions"),
];

pub fn method(name: &str) -> Option<&'static str> {
    METHODS
        .iter()
        .find(|(tool, _)| *tool == name)
        .map(|(_, method)| *method)
}

pub fn tool_names(methods: &[String]) -> Vec<&'static str> {
    std::iter::once("ahap_list_adapters")
        .chain(
            METHODS
                .iter()
                .filter(|(_, m)| methods.iter().any(|x| x == m))
                .map(|(n, _)| *n),
        )
        .collect()
}

pub fn call_args(args: &Value) -> Result<(String, Value), String> {
    let mut params = args
        .as_object()
        .cloned()
        .ok_or("arguments must be an object")?;
    let id = params
        .remove("instance_id")
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|v| !v.is_empty())
        .ok_or("instance_id is required")?;
    Ok((id, Value::Object(params)))
}

pub fn tool_result(result: Result<Value, String>) -> Value {
    match result {
        Ok(value) => json!({"content":[{"type":"text","text":value.to_string()}],"isError":false}),
        Err(error) => json!({"content":[{"type":"text","text":error}],"isError":true}),
    }
}
