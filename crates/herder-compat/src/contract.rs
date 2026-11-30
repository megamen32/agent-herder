use serde::{Deserialize, Serialize};

/// Explicit legacy operations. These schemas expose only the documented
/// compatibility surface and cannot carry arbitrary method names or kwargs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum CompatTask {
    Get { task_ref: String },
    Answer { task_ref: String, request_ref: String, answer: serde_json::Value },
    Cancel { task_ref: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum CompatSkill {
    List { cursor: Option<String> },
    Get { skill_ref: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum CompatChanges {
    Read { cursor: Option<String> },
    Wait { cursor: Option<String>, timeout_ms: u32 },
}

/// TS clients can hide tool advertisements without disabling direct calls.
pub(crate) fn project_catalog(tools: &mut Vec<rmcp::model::Tool>) {
    use std::{env, fs, path::PathBuf};
    use serde_json::Value;
    let path = env::var_os("AGENT_HERDER_CATALOG_POLICY_FILE")
        .filter(|value| !value.is_empty()).map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config/agent-herder/catalog-policy.json")));
    let policy: Value = path.and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or(Value::Null);
    let contains = |key: &str, name: &str| policy[key].as_array()
        .is_some_and(|items| items.iter().any(|value| value.as_str() == Some(name)));
    tools.retain(|tool| {
        let name = tool.name.as_ref();
        let capability = matches!(name, "mesh_snapshot" | "fleet_node_info" | "fleet_session_page" | "list_agents" | "create_session");
        let internal = matches!(name, "session_search_local" | "list_active_sessions_local" | "project_release_lease" | "project_integration");
        capability || contains("show", name) || !(internal || contains("hide", name))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn helper_actions_are_strict_and_have_no_generic_dispatch() {
        assert!(serde_json::from_value::<CompatTask>(json!({"action":"get","task_ref":"t"})).is_ok());
        assert!(serde_json::from_value::<CompatTask>(json!({"action":"answer","task_ref":"t","request_ref":"r","answer":{"text":"ok"}})).is_ok());
        assert!(serde_json::from_value::<CompatTask>(json!({"action":"cancel","task_ref":"t"})).is_ok());
        assert!(serde_json::from_value::<CompatTask>(json!({"action":"execute","method":"tasks/get","kwargs":{}})).is_err());
        assert!(serde_json::from_value::<CompatTask>(json!({"action":"get","task_ref":"t","principal_ref":"root"})).is_err());
    }

}
