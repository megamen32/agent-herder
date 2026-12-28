//! Workspace-scoped ZCode reads. Only the AHAP queue handoff may prepare a
//! cold workspace. A ready-only runtime read never initializes or loads it.
use std::{
    path::Path,
    time::{Duration, SystemTime},
};

use crate::{
    adapters::zcode::{
        connection::{ZcodeConnection, ZcodeInstance},
        directory::names,
    },
    domain::address::SessionAddress,
};
use serde_json::{Value, json};

fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 4096 && !id.chars().any(char::is_control)
}

fn safe_integer(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| *n < 1 << 53)
}

fn project_runtime(id: &str, cwd: &str, snapshot: Option<&Value>) -> Value {
    let mut observation = json!({
        "sessionId": id,
        "observedAt": chrono::DateTime::<chrono::Utc>::from(SystemTime::now()).to_rfc3339(),
        "available": false, "loadedSessionCoverage": "unknown", "queuedInputCount": null,
        "admittedNotStartedCount": null, "idleProof": false
    });
    let reason = match snapshot {
        None => "existing_transport_or_runtime_unavailable",
        Some(value) if !value.is_object() => "native_snapshot_invalid",
        Some(value)
            if value.pointer("/session/sessionId").and_then(Value::as_str) != Some(id)
                || !value["runtime"].is_object()
                || value.pointer("/session/workspace").is_some_and(|w| {
                    !w.is_object()
                        || ["workspacePath", "workspaceIdentity", "workspaceKey"]
                            .iter()
                            .any(|key| w.get(key).is_some_and(|field| !names(field, cwd)))
                }) =>
        {
            "native_snapshot_identity_or_runtime_missing"
        }
        Some(value) => {
            let runtime = &value["runtime"];
            if let (Some(seq), Some(revision), Some(pending)) = (
                safe_integer(&runtime["eventSeq"]),
                safe_integer(&runtime["stateRevision"]),
                runtime["pendingRequestIds"].as_array(),
            ) && pending.iter().all(|v| v.as_str().is_some_and(valid_id))
                && runtime
                    .get("activeTurnId")
                    .is_none_or(|v| v.is_null() || v.as_str().is_some_and(valid_id))
            {
                let live = crate::adapters::zcode::cold_continuation::live_status(value);
                observation["liveStatus"] = json!(live);
                observation["available"] = true.into();
                observation["eventSeq"] = seq.into();
                observation["stateRevision"] = revision.into();
                observation["pendingRequestCount"] = pending.len().into();
                if let Some(status) = value.pointer("/session/status").and_then(Value::as_str)
                    && !status.is_empty()
                    && !matches!(live, Some("running" | "needs_input"))
                {
                    observation["liveStatus"] = status.into();
                }
                if let Some(workspace) = value.pointer("/session/workspace") {
                    for key in ["workspacePath", "workspaceIdentity", "workspaceKey"] {
                        if let Some(field) = workspace.get(key) {
                            observation["workspace"][key] = field.clone();
                        }
                    }
                }
                if let Some(active) = runtime.get("activeTurnId").filter(|v| !v.is_null()) {
                    observation["activeTurnId"] = active.clone();
                }
                return observation;
            }
            "native_snapshot_runtime_invalid"
        }
    };
    observation["reason"] = reason.into();
    observation
}

/// Attach to this configured supervisor only. Opening its loopback socket
/// neither starts the supervisor nor initializes a workspace.
pub async fn observe_instance(
    instance: ZcodeInstance,
    target: &SessionAddress,
    workspace: &Path,
) -> Value {
    let id = &target.native_session_id;
    let Some(cwd) = workspace.to_str().filter(|_| workspace.is_absolute()) else {
        return project_runtime(id, "", None);
    };
    if instance.reference != target.instance || !valid_id(id) {
        return project_runtime(id, cwd, None);
    }
    let Ok(mut connection) = ZcodeConnection::open(instance).await else {
        return project_runtime(id, cwd, None);
    };
    let response = connection
        .request(
            "zcode-agent",
            "readSession",
            json!([{
                "workspacePath":cwd, "workspaceKey":cwd, "workspaceIdentity":cwd, "sessionId":id,
                "runtimePolicy":"existing-only", "messageLimit":1,
            }]),
            Duration::from_secs(5),
        )
        .await;
    let observation = match response {
        Ok(response) => project_runtime(id, cwd, Some(&response.payload)),
        Err(crate::adapters::zcode::connection::ZcodeConnectionError::RemoteRpcError(message))
            if message == "Session runtime is not ready" =>
        {
            let mut observation = project_runtime(id, cwd, None);
            observation["runtimeNotLoaded"] = true.into();
            observation
        }
        Err(_) => project_runtime(id, cwd, None),
    };
    let _ = connection.close().await;
    observation
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cold_supervisor_returns_partial_observation() {
        use crate::domain::address::{InstanceRef, NodeRef};
        let instance = ZcodeInstance::new(
            InstanceRef {
                node: NodeRef("fixture".into()),
                instance_id: "fixture".into(),
            },
            Path::new("/dev/null").to_owned(),
        )
        .unwrap();
        let target = SessionAddress {
            instance: instance.reference.clone(),
            native_session_id: "known".into(),
        };
        let value = observe_instance(instance, &target, Path::new("/work")).await;
        assert_eq!(value["sessionId"], "known");
        assert_eq!(value["available"], false);
        assert_eq!(value["idleProof"], false);
        assert!(value["queuedInputCount"].is_null());
    }

    #[test]
    fn existing_observation_discards_dialogue_and_keeps_queue_unknown() {
        let mut snapshot = json!({"session":{"sessionId":"a","workspace":{"workspacePath":"/w"}},
            "messages":["private dialogue"],"runtime":{"eventSeq":0,"stateRevision":7,"pendingRequestIds":["approval"]}});
        let observe = |v: &Value| project_runtime("a", "/w", Some(v));
        let result = observe(&snapshot);
        assert_eq!(result["available"], true);
        assert_eq!(result["workspace"], json!({"workspacePath":"/w"}));
        assert_eq!(result["pendingRequestCount"], 1);
        assert_eq!(result["idleProof"], false);
        assert!(result["queuedInputCount"].is_null());
        assert!(!result.to_string().contains("private dialogue"));
        assert_eq!(result["liveStatus"], "needs_input");
        snapshot["runtime"]["pendingRequestIds"] = json!([]);
        snapshot["runtime"]["activeTurnId"] = Value::Null;
        snapshot["session"]["status"] = json!("completed");
        assert_eq!(observe(&snapshot)["liveStatus"], "completed");
        snapshot["runtime"]["activeTurnId"] = json!("turn");
        assert_eq!(observe(&snapshot)["liveStatus"], "running");
        // ZCode repeats the registered root, which may end with a slash.
        snapshot["session"]["workspace"]["workspacePath"] = json!("/w/");
        assert_eq!(observe(&snapshot)["available"], true);
        snapshot["runtime"]["eventSeq"] = json!(1u64 << 53);
        assert_eq!(observe(&snapshot)["available"], false);
        snapshot["runtime"]["eventSeq"] = json!(1);
        snapshot["session"]["workspace"]["workspacePath"] = json!("/other");
        assert_eq!(observe(&snapshot)["available"], false);
        snapshot["session"] = json!({"sessionId":"b"});
        assert_eq!(observe(&snapshot)["available"], false);
        assert!(observe(&snapshot)["liveStatus"].is_null());
    }
}
