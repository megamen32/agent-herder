//! Owner cabinet projections. Only explicit owner capabilities may apply changes.
mod runtime;
mod scheduled;
use axum::{
    Json, Router,
    extract::{MatchedPath, Path, State},
    http::StatusCode,
    routing::{get, post},
};
use herder::{application::scoped_stop::mcp_task_server::ScopedTaskServer, mcp::catalog};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

type Error = (StatusCode, Json<Value>);
fn error(status: StatusCode, code: &str) -> Error {
    (
        status,
        Json(json!({"ok":false,"available":false,"error":code})),
    )
}
async fn unavailable(path: MatchedPath) -> Error {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(
            json!({"ok":false,"available":false,"applied":false,"error":"owner_capability_unavailable","route":path.as_str(),"nodes":[],"records":[]}),
        ),
    )
}
/// The cabinet is mounted for one node. Check every supplied selector before
/// touching its store or calling its automation authority.
fn require_local(
    host: &str,
    query: &std::collections::HashMap<String, String>,
    body: &Value,
) -> Result<(), Error> {
    for key in ["hostId", "targetHostId", "node_ref"] {
        if query.get(key).is_some_and(|v| v != host)
            || body.get(key).is_some_and(|v| v.as_str() != Some(host))
        {
            return Err(error(StatusCode::CONFLICT, "owner_host_mismatch"));
        }
    }
    Ok(())
}
#[derive(Clone)]
struct Owner {
    host: String,
    server: Arc<ScopedTaskServer>,
    runtime: PathBuf,
}
impl Owner {
    async fn discover(&self, args: Value) -> Result<Value, Error> {
        let req = catalog::dispatch("discover", args)
            .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid_scope"))?;
        self.server
            .panel_call(req)
            .await
            .filter(|r| r.is_error != Some(true))
            .and_then(|r| r.structured_content)
            .ok_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, "discovery_unavailable"))
    }
    async fn instances(&self) -> Result<Vec<Value>, Error> {
        let value = self
            .discover(json!({"action":"instances","node_ref":self.host}))
            .await?;
        Ok(value["instances"]
            .as_array()
            .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "invalid_inventory"))?
            .iter()
            .filter(|i| i["node_ref"] == self.host.as_str())
            .cloned()
            .collect())
    }
}
async fn adapters(State(owner): State<Owner>) -> Result<Json<Value>, Error> {
    let instances = owner.instances().await?;
    let ids: BTreeSet<_> = instances
        .iter()
        .filter_map(|i| i["harness"].as_str())
        .collect();
    let rows:Vec<_>=ids.into_iter().map(|id|json!({"id":id,"name":id,"status":"registered","enabled":null,"active":null,"ready":null,"capabilities":null})).collect();
    Ok(Json(
        json!({"adapters":rows,"eventSources":[],"eventSourcesAvailable":false,"complete":false}),
    ))
}
async fn projects(
    State(owner): State<Owner>,
    Path(harness): Path<String>,
) -> Result<Json<Value>, Error> {
    let instances = owner.instances().await?;
    let mut matching = instances
        .iter()
        .filter(|i| i["harness"] == harness.as_str());
    let row = matching
        .next()
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "unknown_harness"))?;
    if matching.next().is_some() {
        return Err(error(StatusCode::CONFLICT, "ambiguous_instance"));
    }
    let id = row["instance_ref"]
        .as_str()
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "missing_instance"))?;
    let v = owner
        .discover(json!({"action":"projects","instance_ref":id}))
        .await?;
    let rows = v["projects"]
        .as_array()
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "invalid_projects"))?;
    let projects:Vec<_>=rows.iter().filter_map(|r|{
        let id=r.pointer("/native/id").or(r.get("project_ref"))?.as_str()?;
        Some(json!({"id":id,"name":r.pointer("/native/name").and_then(Value::as_str).unwrap_or(id)}))
    }).collect();
    Ok(Json(json!({"projects":projects,"complete":v["complete"]})))
}
pub fn routes(home: PathBuf, host: String, server: Arc<ScopedTaskServer>) -> Router {
    Router::new()
        .route("/api/harness-runtime", get(runtime::get).put(runtime::set))
        .route("/api/adapters", get(adapters))
        .route("/api/adapters/events", get(unavailable))
        .route("/api/adapters/{id}", post(unavailable))
        .route("/api/automation/project-launch", post(unavailable))
        .route("/api/sessions/{harness}/projects", get(projects))
        .route(
            "/api/sessions/{harness}/{id}/move-to-project",
            post(unavailable),
        )
        .route("/api/rag/index", post(unavailable).delete(unavailable))
        .route("/api/jobs", get(unavailable))
        .route("/api/jobs/{id}", get(unavailable))
        .route("/api/jobs/{id}/cancel", post(unavailable))
        .route("/api/scheduled-tasks", get(scheduled::list))
        .route("/api/scheduled-tasks/{kind}/{id}", post(scheduled::cancel))
        .with_state(Owner {
            runtime: runtime::path(&home),
            host,
            server,
        })
}
