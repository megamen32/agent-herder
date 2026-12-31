mod run_stream;

use super::{Error, Panel};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, patch, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SaveWorkflow {
    name: String,
    source: String,
    expected_revision: Option<u64>,
    keep_days: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateWorkflow {
    source: String,
    expected_revision: u64,
    keep_days: Option<u64>,
}

/// Changes only the kind: 0 = permanent, 1..=365 = temporary days.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetKind {
    keep_days: u64,
    expected_revision: Option<u64>,
}

#[derive(Deserialize)]
struct ListFilter {
    archived: Option<bool>,
}

#[derive(Deserialize)]
struct Revision {
    revision: u64,
}

#[derive(Deserialize)]
struct NameFilter {
    name: Option<String>,
}

#[derive(Deserialize)]
struct RunFilter {
    name: Option<String>,
    state: Option<String>,
    limit: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunWorkflow {
    #[serde(default)]
    args: Value,
    request_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateAutomation {
    revision: u64,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetState {
    value: Value,
    #[serde(default)]
    secret: bool,
    metadata: Option<Value>,
    revision: Option<u64>,
    request_key: Option<String>,
}

async fn list(State(panel): State<Panel>, Query(filter): Query<ListFilter>) -> Result<Json<Value>, Error> {
    panel.call("workflow_list", list_arguments(filter.archived)).await.map(Json)
}

fn list_arguments(archived: Option<bool>) -> Value {
    archived.map_or_else(|| json!({}), |archived| json!({"archived": archived}))
}

async fn set_kind(
    State(panel): State<Panel>,
    Path(name): Path<String>,
    Json(input): Json<SetKind>,
) -> Result<Json<Value>, Error> {
    require_addressable_name(&name)?;
    panel
        .call(
            "workflow_save",
            json!({"name":name, "keep_days":input.keep_days, "expected_revision":input.expected_revision}),
        )
        .await
        .map(Json)
}

fn require_addressable_name(name: &str) -> Result<(), Error> {
    if matches!(name, "." | "..") {
        return Err(super::error(axum::http::StatusCode::BAD_REQUEST, "workflow_name_not_addressable"));
    }
    Ok(())
}

async fn create(
    State(panel): State<Panel>,
    Json(input): Json<SaveWorkflow>,
) -> Result<Json<Value>, Error> {
    require_addressable_name(&input.name)?;
    panel
        .call(
            "workflow_save",
            json!({
                "name":input.name,
                "source":input.source,
                "expected_revision":input.expected_revision.unwrap_or(0),
                "keep_days":input.keep_days,
            }),
        )
        .await
        .map(Json)
}

async fn get_one(
    State(panel): State<Panel>,
    Path(name): Path<String>,
) -> Result<Json<Value>, Error> {
    panel
        .call("workflow_get", json!({"name":name}))
        .await
        .map(Json)
}

async fn update(
    State(panel): State<Panel>,
    Path(name): Path<String>,
    Json(input): Json<UpdateWorkflow>,
) -> Result<Json<Value>, Error> {
    require_addressable_name(&name)?;
    panel
        .call(
            "workflow_save",
            json!({
                "name":name,
                "source":input.source,
                "expected_revision":input.expected_revision,
                "keep_days":input.keep_days,
            }),
        )
        .await
        .map(Json)
}

async fn remove(
    State(panel): State<Panel>,
    Path(name): Path<String>,
    Query(input): Query<Revision>,
) -> Result<Json<Value>, Error> {
    panel
        .call(
            "workflow_delete",
            json!({"name":name,"revision":input.revision}),
        )
        .await
        .map(Json)
}

async fn revisions(
    State(panel): State<Panel>,
    Path(name): Path<String>,
) -> Result<Json<Value>, Error> {
    panel
        .call("workflow_get", json!({"name":name,"show":"revisions"}))
        .await
        .map(Json)
}

async fn list_automations(
    State(panel): State<Panel>,
    Query(filter): Query<NameFilter>,
) -> Result<Json<Value>, Error> {
    panel
        .call("workflow_get", json!({"name":filter.name,"show":"automations"}))
        .await
        .map(Json)
}

async fn update_automation(
    State(panel): State<Panel>,
    Path(automation_ref): Path<String>,
    Json(input): Json<UpdateAutomation>,
) -> Result<Json<Value>, Error> {
    panel
        .call(
            "workflow_automation_update",
            json!({
                "automation_ref":automation_ref,
                "revision":input.revision,
                "enabled":input.enabled,
            }),
        )
        .await
        .map(Json)
}

async fn list_runs(
    State(panel): State<Panel>,
    Query(filter): Query<RunFilter>,
) -> Result<Json<Value>, Error> {
    panel
        .call(
            "workflow_runs",
            json!({"name":filter.name,"state":filter.state,"limit":filter.limit}),
        )
        .await
        .map(Json)
}

async fn run(
    State(panel): State<Panel>,
    Path(name): Path<String>,
    Json(input): Json<RunWorkflow>,
) -> Result<Json<Value>, Error> {
    panel
        .call("workflow_run", json!({"name":name,"args":input.args,"request_key":input.request_key}))
        .await
        .map(Json)
}

async fn run_status(
    State(panel): State<Panel>,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, Error> {
    panel
        .call("workflow_status", json!({"run_id":run_id}))
        .await
        .map(Json)
}

async fn cancel_run(
    State(panel): State<Panel>,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, Error> {
    panel
        .call("workflow_cancel", json!({"run_id":run_id}))
        .await
        .map(Json)
}

async fn definition_graph(
    State(panel): State<Panel>,
    Path(name): Path<String>,
) -> Result<Json<Value>, Error> {
    panel
        .call("workflow_graph", json!({"name":name}))
        .await
        .map(Json)
}

async fn run_graph(
    State(panel): State<Panel>,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, Error> {
    panel
        .call("workflow_graph", json!({"run_id":run_id}))
        .await
        .map(Json)
}

async fn list_state(
    State(panel): State<Panel>,
    Path(name): Path<String>,
) -> Result<Json<Value>, Error> {
    panel
        .call("workflow_state_list", json!({"name":name}))
        .await
        .map(Json)
}

async fn set_state(
    State(panel): State<Panel>,
    Path((name, key)): Path<(String, String)>,
    Json(input): Json<SetState>,
) -> Result<Json<Value>, Error> {
    panel
        .call(
            "workflow_state_set",
            json!({
                "name":name,
                "key":key,
                "value":input.value,
                "secret":input.secret,
                "metadata":input.metadata,
                "revision":input.revision,
                "request_key":input.request_key,
            }),
        )
        .await
        .map(Json)
}

async fn delete_state(
    State(panel): State<Panel>,
    Path((name, key)): Path<(String, String)>,
    Query(input): Query<Revision>,
) -> Result<Json<Value>, Error> {
    panel
        .call(
            "workflow_state_set",
            json!({"name":name,"key":key,"revision":input.revision,"delete":true}),
        )
        .await
        .map(Json)
}

pub fn routes() -> Router<Panel> {
    Router::new()
        .route("/api/workflows", get(list).post(create))
        .route(
            "/api/workflows/{name}",
            get(get_one).put(update).patch(set_kind).delete(remove),
        )
        .route("/api/workflows/{name}/revisions", get(revisions))
        .route("/api/workflows/{name}/runs", post(run))
        .route("/api/workflows/{name}/graph", get(definition_graph))
        .route("/api/workflows/{name}/state", get(list_state))
        .route(
            "/api/workflows/{name}/state/{key}",
            put(set_state).delete(delete_state),
        )
        .route("/api/workflow-automations", get(list_automations))
        .route(
            "/api/workflow-automations/{automation_ref}",
            patch(update_automation),
        )
        .route("/api/workflow-runs", get(list_runs))
        .route("/api/workflow-runs/{run_id}", get(run_status))
        .route("/api/workflow-runs/{run_id}/cancel", post(cancel_run))
        .route("/api/workflow-runs/{run_id}/graph", get(run_graph))
        .route("/api/workflow-runs/{run_id}/graph/stream", get(run_stream::subscribe))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use herder::{
        application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer},
        auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
        workflows::WorkflowApplication,
    };
    use std::sync::Arc;

    #[tokio::test]
    async fn workflow_rest_guards_reads_and_streams_and_returns_compiler_diagnostics() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let authority = ScopedAuthority::new(database.clone(), directory.path().join("gate"), "test".into()).unwrap();
        let jobs = Arc::new(WorkflowApplication::open_jobs(&database).unwrap());
        let run = jobs.start("workflow", "chat-inspection", None).unwrap();
        let panel = Panel {
            sources: crate::panel::fixed_sources(Vec::new()),
            server: Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("test-owner".into()),
            }), None),
                vec![], Arc::new(authority), Arc::new(WorkflowApplication::open_with_jobs(&database, Arc::clone(&jobs)).unwrap()))).into(),
            harness: "codex".into(), host: "test".into(),
        };
        let oauth = Arc::new(crate::oauth::OAuthService::new(directory.path().join("oauth.json"),
            "http://localhost".into(), "http://localhost/mcp".into()));
        let router = Router::new()
            .nest(
                "/guarded",
                super::super::routes(panel.clone(), Some(oauth), true, true, false),
            )
            .merge(super::super::routes(panel, None, false, false, false));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let guarded = client.get(format!("{base}/guarded/api/workflows")).send().await.unwrap();
        assert_eq!(guarded.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(guarded.json::<Value>().await.unwrap()["error"], "owner_sso_required");
        let stream_path = format!("/api/workflow-runs/{}/graph/stream", run.id);
        let guarded = client.get(format!("{base}/guarded{stream_path}")).send().await.unwrap();
        assert_eq!(guarded.status(), StatusCode::UNAUTHORIZED);

        let mut stream = client.get(format!("{base}{stream_path}"))
            .timeout(std::time::Duration::from_secs(10)).send().await.unwrap();
        assert_eq!(stream.status(), StatusCode::OK);
        let mut events = String::new();
        async fn next_graph(stream: &mut reqwest::Response, pending: &mut String) -> Value {
            loop {
                while let Some(end) = pending.find("\\n\\n") {
                    let frame: String = pending.drain(..end + 2).collect();
                    if let Some(data) = frame.lines().find_map(|line| line.strip_prefix("data: ")) {
                        return serde_json::from_str::<Value>(data).unwrap()["graph"].clone();
                    }
                }
                let chunk = stream.chunk().await.unwrap().expect("graph stream remained open");
                // The fixture only emits ASCII; buffer until a complete SSE frame arrives.
                pending.push_str(std::str::from_utf8(&chunk).unwrap());
            }
        }
        let first = next_graph(&mut stream, &mut events).await;
        assert_eq!(first["run_id"], run.id);
        assert_eq!(first["status"], "queued");
        jobs.update(&run.id, |job| {
            job.state = herder::application::automation_jobs::JobState::Waiting;
            job.metadata = Some(json!({
                "workflow":"demo",
                "pending":[{"kind":"agent.ask","key":"step"}],
                "dispatch":{"step":{"session_ref":"session:child","created_child":true}}
            }));
        }).unwrap().unwrap();
        let current = next_graph(&mut stream, &mut events).await;
        assert_eq!(current["status"], "waiting");
        assert_eq!(current["nodes"][0]["kind"], "agent.ask");
        assert_eq!(current["nodes"][0]["status"], "pending");
        assert_eq!(current["child_sessions"], json!([{"session_ref":"session:child"}]));
        drop(stream);
        for name in [".", ".."] {
            let rejected = client.post(format!("{base}/api/workflows"))
                .json(&json!({"name": name, "source": "async function main() { return 1; }"}))
                .send().await.unwrap();
            assert_eq!(rejected.status(), StatusCode::BAD_REQUEST, "{name}");
            assert_eq!(rejected.json::<Value>().await.unwrap()["error"], "workflow_name_not_addressable");
        }
        let listing = client.get(format!("{base}/api/workflows")).send().await.unwrap()
            .json::<Value>().await.unwrap();
        assert!(listing["workflows"].as_array().unwrap().iter().all(|row| row["name"] != "." && row["name"] != ".."));
        let invalid = client.post(format!("{base}/api/workflows"))
            .json(&json!({"name":"invalid","source":"async function main() { return missingVariable; }"}))
            .send().await.unwrap();
        assert_eq!(invalid.status(), StatusCode::CONFLICT);
        let body = invalid.json::<Value>().await.unwrap();
        assert_eq!(body["error"], "workflow_compile_failed");
        assert!(body["message"].as_str().is_some_and(|message| message.contains("missingVariable")), "{body}");
        server.abort();
    }

    #[test]
    fn rest_name_addressability_is_a_data_only_boundary_decision() {
        for (name, allowed) in [(".", false), ("..", false), ("release", true), ("release.v2", true), ("review/release", true)] {
            assert_eq!(require_addressable_name(name).is_ok(), allowed, "{name}");
        }
    }

    #[test]
    fn workflow_management_route_contract_builds_and_accepts_camel_case_revisions() {
        let _: Router<Panel> = routes();
        let save: SaveWorkflow = serde_json::from_value(json!({
            "name":"release",
            "source":"export default async function main() {}",
            "expectedRevision":3,
        }))
        .unwrap();
        assert_eq!(save.expected_revision, Some(3));
        let kind: SetKind = serde_json::from_value(json!({"keepDays":0,"expectedRevision":2})).unwrap();
        assert_eq!((kind.keep_days, kind.expected_revision), (0, Some(2)));
        let update: UpdateWorkflow = serde_json::from_value(json!({"source":"s","expectedRevision":1,"keepDays":14})).unwrap();
        assert_eq!(update.keep_days, Some(14));
        assert_eq!(list_arguments(None), json!({}));
        assert_eq!(list_arguments(Some(true)), json!({"archived": true}));
        let state: SetState = serde_json::from_value(json!({
            "value":"secret",
            "secret":true,
            "requestKey":"request-1",
            "metadata":{"httpOrigin":"https://example.com"},
        }))
        .unwrap();
        assert!(state.secret);
        assert_eq!(state.request_key.as_deref(), Some("request-1"));
        assert_eq!(state.metadata.unwrap()["httpOrigin"], "https://example.com");
    }
}
