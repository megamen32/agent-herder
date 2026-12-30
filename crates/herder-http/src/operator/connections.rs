//! Owner cabinet projections. Only explicit owner capabilities may apply changes.
mod runtime;
mod scheduled;
use super::adapter_listing;
use axum::{
    extract::{MatchedPath, Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use herder::mcp::catalog;
use herder_http::primary::Primary;
use serde_json::{json, Value};
use std::path::PathBuf;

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
pub(super) struct Owner {
    pub(super) host: String,
    pub(super) server: Primary,
    pub(super) runtime: PathBuf,
}
impl Owner {
    pub(super) async fn discover(&self, tool: &str, args: Value) -> Result<Value, Error> {
        let req = catalog::dispatch(tool, args)
            .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid_scope"))?;
        self.server
            .panel_call(req)
            .await
            .filter(|r| r.is_error != Some(true))
            .and_then(|r| r.structured_content)
            .ok_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, "discovery_unavailable"))
    }
    pub(super) async fn instances(&self) -> Result<Vec<Value>, Error> {
        let value = self
            .discover("discover_instances", json!({"node_ref":self.host}))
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
    Ok(Json(adapter_listing::listing(&instances)))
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
        .discover(
            "discover_instances",
            json!({"kind":"projects","instance_ref":id}),
        )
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
pub fn routes(home: PathBuf, host: String, server: Primary) -> Router {
    Router::new()
        .route("/api/harness-runtime", get(runtime::get).put(runtime::set))
        .route("/api/adapters", get(adapters))
        .route(
            "/api/extensions",
            get(super::extensions::list).post(super::extensions::switch),
        )
        .route("/api/sessions/{harness}/projects", get(projects))
        .route(
            "/api/sessions/{harness}/{id}/move-to-project",
            post(unavailable),
        )
        .route("/api/scheduled-tasks", get(scheduled::list))
        .route("/api/scheduled-tasks/{kind}/{id}", post(scheduled::cancel))
        .with_state(Owner {
            runtime: runtime::path(&home),
            host,
            server,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder::{
        application::scoped_stop::{mcp_task_server::ScopedTaskServer, ScopedAuthority},
        auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
        mcp::transport::{ApplicationFuture, ApplicationPort},
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    struct NoIndexOwner(AtomicUsize);
    impl ApplicationPort for NoIndexOwner {
        fn call<'a>(
            &'a self,
            _identity: &'a ConnectionIdentity,
            _request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                self.0.fetch_add(1, Ordering::SeqCst);
                None
            })
        }
    }

    #[tokio::test]
    async fn retired_adapter_events_get_and_retired_posts_are_not_served() {
        let dir = tempfile::tempdir().unwrap();
        let authority = Arc::new(ScopedAuthority::new(dir.path().join("db"),dir.path().join("gate"),"fixture".into()).unwrap());
        let fixture = Arc::new(NoIndexOwner(AtomicUsize::new(0)));
        let owner = Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal {id:PrincipalId("fixture-owner".into())}),None),vec![],authority,fixture.clone()));
        let router = routes(dir.path().to_path_buf(),"fixture-host".into(),owner.into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}",listener.local_addr().unwrap());
        let server = tokio::spawn(async move {axum::serve(listener,router).await.unwrap()});
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let retired_get = client.get(format!("{base}/api/adapters/events")).send().await.unwrap().status();
        let retired_adapter_post = client.post(format!("{base}/api/adapters/fixture-adapter")).send().await.unwrap().status();
        let retired_project_launch = client.post(format!("{base}/api/automation/project-launch")).send().await.unwrap().status();
        assert_eq!(fixture.0.load(Ordering::SeqCst),0);
        assert_eq!(retired_adapter_post,reqwest::StatusCode::NOT_FOUND);
        assert_eq!(retired_project_launch,reqwest::StatusCode::NOT_FOUND);
        assert_eq!(retired_get,reqwest::StatusCode::NOT_FOUND);
        server.abort();
    }

    #[tokio::test]
    async fn retired_manual_rag_index_methods_do_not_call_owner() {
        let dir = tempfile::tempdir().unwrap();
        let authority = Arc::new(ScopedAuthority::new(dir.path().join("db"),dir.path().join("gate"),"fixture".into()).unwrap());
        let fixture = Arc::new(NoIndexOwner(AtomicUsize::new(0)));
        let owner = Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal {id:PrincipalId("fixture-owner".into())}),None),vec![],authority,fixture.clone()));
        let router = routes(dir.path().to_path_buf(),"fixture-host".into(),owner.into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}",listener.local_addr().unwrap());
        let server = tokio::spawn(async move {axum::serve(listener,router).await.unwrap()});
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for method in [reqwest::Method::POST,reqwest::Method::DELETE] {
            let response = client.request(method, format!("{base}/api/rag/index")).json(&json!({})).send().await.unwrap();
            assert_eq!(response.status(),reqwest::StatusCode::NOT_FOUND);
        }
        assert_eq!(fixture.0.load(Ordering::SeqCst),0);
        server.abort();
    }
}
