use super::{Error, Owner, error, require_local};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::{get, post},
};
use herder::mcp::catalog;
use serde_json::{Value, json};
use std::collections::HashMap;

fn response_error(code: &str) -> Error {
    error(StatusCode::SERVICE_UNAVAILABLE, code)
}

async fn call(owner: &Owner, tool: &str, args: Value) -> Result<Value, Error> {
    let request = catalog::dispatch(tool, args)
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid_extension_request"))?;
    let result = owner
        .server
        .panel_call(request)
        .await
        .ok_or_else(|| response_error("extension_owner_unavailable"))?;
    if result.is_error == Some(true) {
        return Err(response_error("extension_owner_rejected"));
    }
    result
        .structured_content
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "missing_extension_response"))
}

/// Pure projection of one owner-instance response into rows the page can render.
pub(super) fn skill_rows(instance_ref: &str, harness: &str, value: &Value) -> Vec<Value> {
    value
        .get("extensions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|row| row.get("kind").and_then(Value::as_str) == Some("skill"))
        .filter_map(|row| {
            let name = row.get("name").and_then(Value::as_str)?;
            Some(json!({
                "name": name,
                "harness": harness,
                "instanceRef": instance_ref,
                "status": row.get("status").and_then(Value::as_str).unwrap_or("unknown"),
                "description": row.get("description").and_then(Value::as_str),
            }))
        })
        .collect()
}

pub(super) async fn list(State(owner): State<Owner>) -> Result<Json<Value>, Error> {
    let instances = owner.instances().await?;
    let mut skills = Vec::new();
    let mut harnesses = Vec::new();
    for instance in instances {
        let Some(instance_ref) = instance.get("instance_ref").and_then(Value::as_str) else {
            continue;
        };
        let harness = instance
            .get("harness")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        harnesses.push(json!({"id": harness, "instanceRef": instance_ref}));
        let value = call(&owner, "extension_list", json!({"instance_ref": instance_ref})).await?;
        skills.extend(skill_rows(instance_ref, harness, &value));
    }
    Ok(Json(json!({"ok": true, "skills": skills, "harnesses": harnesses})))
}

pub(super) async fn disable(
    State(owner): State<Owner>,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, Error> {
    require_local(&owner.host, &query, &body)?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "skill_name_required"))?;
    let instances = owner.instances().await?;
    let mut results = Vec::new();
    for instance in instances {
        let Some(instance_ref) = instance.get("instance_ref").and_then(Value::as_str) else {
            continue;
        };
        let harness = instance
            .get("harness")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let result = call(
            &owner,
            "extension_set",
            json!({
                "instance_ref": instance_ref,
                "change": "remove",
                "kind": "skill",
                "name": name,
            }),
        )
        .await;
        results.push(json!({
            "harness": harness,
            "instanceRef": instance_ref,
            "ok": result.is_ok(),
            "result": result.ok(),
        }));
    }
    Ok(Json(json!({"ok": true, "name": name, "results": results})))
}

pub(super) fn routes(owner: Owner) -> Router {
    Router::new()
        .route("/api/skills", get(list).post(disable))
        .with_state(owner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_rows_keeps_only_skill_extensions_and_names_owner_instance() {
        let rows = skill_rows(
            "instance-1",
            "codex",
            &json!({
                "extensions": [
                    {"kind":"skill","name":"docs","status":"installed","description":"Docs"},
                    {"kind":"mcp","name":"server","status":"working"},
                    {"kind":"skill","name":"lint","status":"disabled"}
                ]
            }),
        );
        assert_eq!(
            rows,
            vec![
                json!({"name":"docs","harness":"codex","instanceRef":"instance-1","status":"installed","description":"Docs"}),
                json!({"name":"lint","harness":"codex","instanceRef":"instance-1","status":"disabled","description":null})
            ]
        );
    }
}
