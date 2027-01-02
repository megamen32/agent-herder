//! AHAP projection of historical (not runnable) Fast Agent sessions.
use super::{inventory, project_history};
use crate::{adapters::ahap_dispatch::Call, application::models::fast_agent_config};
use serde_json::{json, Value};
use std::path::Path;

pub const HARNESS: &str = "fast-agent-archive";

pub fn call(home: &Path, host: &str, call: &Call) -> Result<Value, ()> {
    let params = &call.params;
    match call.method() {
        "init" => Ok(Value::Null),
        "listModels" => {
            let config = std::fs::read(home.join("fast-agent.yaml")).map_err(|_| ())?;
            let config = serde_yaml_ng::from_slice(&config).map_err(|_| ())?;
            Ok(json!(fast_agent_config(&config)
                .into_iter()
                .map(|row| row.id)
                .collect::<Vec<_>>()))
        }
        "listSessions" => {
            let (rows, _) = inventory(home, None)?;
            Ok(rows
                .into_iter()
                .filter_map(|(id, row)| {
                    let (dir, meta, _) = row?;
                    Some(session(&id, host, &dir, &meta))
                })
                .collect())
        }
        "getSession" | "getSessionMessages" => {
            let requested = params.id.as_deref().ok_or(())?;
            let id = requested.strip_prefix("fast-agent:").unwrap_or(requested);
            let (mut rows, _) = inventory(home, Some(id))?;
            let (dir, meta, history) = rows.remove(id).flatten().ok_or(())?;
            if call.method() == "getSession" {
                Ok(session(requested, host, &dir, &meta))
            } else {
                Ok(json!(message_tail(&project_history(id, &history)?, params.limit)))
            }
        }
        _ => Err(()),
    }
}

fn message_tail(rows: &[Value], limit: Option<u32>) -> &[Value] {
    &rows[rows.len().saturating_sub(limit.unwrap_or(200) as usize)..]
}

#[test]
fn archive_limits_the_projected_tail_without_renumbering_messages() {
    let rows = [json!({"id":"s:0"}), json!({"id":"s:1"})];
    assert_eq!(message_tail(&rows, Some(1)), &rows[1..]);
    assert!(message_tail(&rows, Some(0)).is_empty());
    assert_eq!(message_tail(&rows, None), &rows[..]);
}

fn session(id: &str, host: &str, dir: &Path, meta: &Value) -> Value {
    json!({
        "id":id, "harness":HARNESS, "status":"stopped",
        "title":meta["title"].as_str().unwrap_or(id),
        "cwd":dir, "hostId":host, "needsPermission":false,
        "lastActivity":meta["last_activity"].as_str().unwrap_or("1970-01-01T00:00:00Z"), "meta":{"readOnly":true}
    })
}

#[test]
fn archive_keeps_the_exact_requested_native_identity_and_is_read_only() {
    let row = session(
        "fast-agent:old",
        "fixture",
        Path::new("/old/session"),
        &json!({}),
    );
    assert_eq!(row["id"], "fast-agent:old");
    assert_eq!(row["harness"], HARNESS);
    assert_eq!(row["meta"]["readOnly"], true);
}
