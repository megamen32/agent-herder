use super::{Error, Owner, error};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use herder::mcp::catalog;
use serde_json::{Value, json};

async fn call(owner: &Owner, tool: &str, args: Value) -> Result<Value, Error> {
    let request = catalog::dispatch(tool, args)
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid_automation_request"))?;
    let r = owner
        .server
        .panel_call(request)
        .await
        .ok_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, "automation_unavailable"))?;
    if r.is_error == Some(true) {
        let code = r
            .structured_content
            .as_ref()
            .and_then(|v| v["code"].as_str());
        return Err(match code {
            Some("revision_conflict" | "wake_dispatch_in_progress") => {
                error(StatusCode::CONFLICT, "schedule_changed")
            }
            Some("rule_not_found") => error(StatusCode::NOT_FOUND, "schedule_not_found"),
            _ => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "schedule_owner_unavailable",
            ),
        });
    }
    r.structured_content
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "missing_schedule"))
}
fn project(v: &Value, host: &str) -> Option<Value> {
    if !matches!(v["kind"].as_str(), Some("timer" | "session_completion"))
        || v.pointer("/owner/node_ref")?.as_str()? != host
    {
        return None;
    }
    let state = v["status"].as_str()?;
    let active = matches!(
        state,
        "waiting" | "armed" | "scheduled" | "blocked" | "paused"
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    Some(
        json!({"kind":"resume-after","id":v["rule_ref"].as_str()?,"state":state,"harness":v.pointer("/owner/harness")?.as_str()?,"sessionId":v.pointer("/owner/native_session_id")?.as_str()?,"sessionTitle":null,"project":null,"requestId":v["request_key"],"message":v.pointer("/rule/wake_message").and_then(Value::as_str).unwrap_or("").chars().take(240).collect::<String>(),"createdAt":v["created_at"],"dueAt":v["due_at"],"lastWakeAt":null,"sequence":null,"reason":null,"overdue":active&&v["due_unix_ms"].as_u64().is_some_and(|n|(n as u128)<now),"actions":if active{vec!["cancel"]}else{vec![]}}),
    )
}
pub(super) async fn list(State(owner): State<Owner>) -> Result<Json<Value>, Error> {
    let v = call(&owner, "automation_list", json!({})).await?;
    let rows = v["rules"]
        .as_array()
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "invalid_schedule_list"))?;
    if v["source"] != "scoped_canonical_waits"
        && !rows.iter().any(|r| project(r, &owner.host).is_some())
    {
        return Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "wait_owner_unavailable",
        ));
    }
    let tasks: Vec<_> = rows
        .iter()
        .filter_map(|r| project(r, &owner.host))
        .collect();
    let now: chrono::DateTime<chrono::Utc> = std::time::SystemTime::now().into();
    Ok(Json(
        json!({"tasks":tasks,"sources":{"cadence":false,"resumeAfter":true},"errors":[{"source":"cadence","error":"cadence_owner_unavailable"}],"generatedAt":now.to_rfc3339()}),
    ))
}
pub(super) async fn cancel(
    State(owner): State<Owner>,
    Path((kind, id)): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, Error> {
    super::require_local(&owner.host, &query, &body)?;
    if kind == "cadence" {
        return Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "cadence_owner_unavailable",
        ));
    }
    if kind != "resume-after" || !id.starts_with("wait-rule:") {
        return Err(error(StatusCode::NOT_FOUND, "unknown_schedule"));
    }
    if body["action"] != "cancel" {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_action"));
    }
    let current = call(&owner, "automation_get", json!({"rule_ref":id})).await?;
    let task = project(&current, &owner.host)
        .filter(|v| v["id"] == id.as_str())
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "unknown_schedule"))?;
    if task["state"] == "cancelled" {
        return Ok(Json(json!({"task":task})));
    }
    if task["actions"].as_array().is_none_or(Vec::is_empty) {
        return Err(error(StatusCode::CONFLICT, "schedule_not_cancellable"));
    }
    let revision = current["revision"]
        .as_u64()
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "missing_revision"))?;
    let saved = call(
        &owner,
        "automation_delete",
        json!({"rule_ref":id,"revision":revision}),
    )
    .await?;
    let updated = project(&saved, &owner.host)
        .filter(|v| v["id"] == id.as_str() && v["state"] == "cancelled")
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "missing_cancellation_receipt"))?;
    Ok(Json(json!({"task":updated})))
}
