#[cfg(test)]
mod capacity_integration;
mod active;
mod autopilot;
mod autostart;
mod busy;
mod actions;
mod attachments;
mod chats;
mod listing;
#[cfg(test)]
mod listing_integration;
pub use listing::Source;
mod events;
mod inspect;
mod rag;
mod readiness;
mod transcript;
mod workflows;

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use herder::{application::scoped_stop::mcp_task_server::ScopedTaskServer, mcp::catalog};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone)]
pub struct Panel {
    pub sources: Arc<Vec<Source>>,
    pub server: Arc<ScopedTaskServer>,
    pub harness: String,
    pub host: String,
}
type Error = (StatusCode, Json<Value>);
fn error(status: StatusCode, code: &str) -> Error {
    (status, Json(json!({"error":code})))
}
impl Panel {
    async fn call(&self, name: &str, args: Value) -> Result<Value, Error> {
        for attempt in 0.. {
            match self.call_once(name, args.clone()).await {
                Err(e) if busy::retry_read(name, e.1.0["error"].as_str().unwrap_or(""), attempt) => {
                    let delay = busy::READ_RETRY_DELAYS_MS[attempt];
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                }
                done => return done,
            }
        }
        unreachable!()
    }
    async fn call_once(&self, name: &str, args: Value) -> Result<Value, Error> {
        let request = if name == "session_list" {
            listing::snapshot_request()
        } else {
            catalog::dispatch(name, args)
                .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid arguments"))?
        };
        let result = self
            .server
            .panel_call(request)
            .await
            .ok_or_else(|| error(StatusCode::NOT_IMPLEMENTED, "unsupported"))?;
        let value = result.structured_content.unwrap_or(Value::Null);
        if result.is_error == Some(true) {
            let code = value["code"].as_str().unwrap_or("operation_failed");
            let unknown = code == "outcome_unknown" || value["effect"] == "unknown";
            let mut body = json!({"error": code, "admissionUnknown": unknown});
            if name == "workflow_save"
                && code == "workflow_compile_failed"
                && let Some(message) = value["message"].as_str()
            {
                body["message"] = json!(message);
            }
            return Err((StatusCode::CONFLICT, Json(body)));
        }
        Ok(value)
    }
    fn row(&self, row: &Value) -> Result<Value, Error> {
        Self::source_row(row, &self.harness, &self.host)
    }
    fn source_row(row: &Value, harness: &str, host: &str) -> Result<Value, Error> {
        let id = row
            .get("id")
            .or_else(|| row.pointer("/address/native_session_id"))
            .and_then(Value::as_str)
            .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "missing native identity"))?;
        let mut native = row["native"]
            .as_object()
            .or_else(|| row.as_object())
            .cloned()
            .unwrap_or_default();
        // A registered row the adapter no longer sees carries nulls (model,
        // cwd, title); the panel reads absent fields, never null strings.
        native.retain(|_, value| !value.is_null());
        native.insert("id".into(), json!(id));
        native.insert("harness".into(), json!(harness));
        native.insert("hostId".into(), json!(host));
        if let Some(parent) = parent_key(row, harness) {
            let meta = native.entry("meta").or_insert_with(|| json!({}));
            if let Some(fields) = meta.as_object_mut() {
                fields.insert("parentSessionKey".into(), json!(parent));
            }
        }
        if let Some(held) = row.pointer("/human_stop/held").and_then(Value::as_bool) {
            let meta = native.entry("meta").or_insert_with(|| json!({}));
            if let Some(fields) = meta.as_object_mut() {
                fields.insert("humanStopHeld".into(), json!(held));
            }
        }
        let title = row["title"].as_str().or_else(|| native.get("title")?.as_str()).unwrap_or_default();
        native.insert("title".into(), json!(title));
        native.entry("status").or_insert(json!("unknown"));
        Ok(Value::Object(native))
    }
    async fn target(
        &self,
        harness: &str,
        host: Option<&str>,
        id: &str,
    ) -> Result<(Self, Value), Error> {
        // The shared registry checks grants and ambiguity across all bindings,
        // independently of adapter health and paginated native observations.
        let mut args = json!({"harness":harness,"native_session_id":id});
        if let Some(host) = host {
            args["node_ref"] = json!(host);
        }
        let mapping = self.call("session_resolve", args).await.map_err(|e| {
            if e.1.0["error"] == "native_session_not_registered" {
                error(StatusCode::NOT_FOUND, "unknown session")
            } else {
                e
            }
        })?;
        let owner = &mapping["owner"];
        let source = self
            .sources
            .iter()
            .find(|s| {
                matches_owner(
                    owner,
                    (&s.instance, &s.host, &s.harness),
                    (host, harness, id),
                )
            })
            .ok_or_else(|| error(StatusCode::CONFLICT, "unverified owner"))?;
        let panel = Self {
            server: source.server.clone(),
            host: source.host.clone(),
            harness: source.harness.clone(),
            sources: self.sources.clone(),
        };
        Ok((panel, mapping))
    }
}

fn matches_owner(
    owner: &Value,
    source: (&str, &str, &str),
    target: (Option<&str>, &str, &str),
) -> bool {
    let (instance, node, kind) = source;
    let (host, harness, id) = target;
    kind == harness
        && host.is_none_or(|h| h == node)
        && owner["instance_ref"] == instance
        && owner["node_ref"] == node
        && owner["native_session_id"] == id
        && owner["harness"] == harness
}

/// The panel key of the session that created or spawned this one: the
/// recorded parent, else the native parent thread of the same harness.
fn parent_key(row: &Value, harness: &str) -> Option<String> {
    let recorded = &row["parentSession"];
    if let (Some(h), Some(id)) = (recorded["harness"].as_str(), recorded["nativeSessionId"].as_str()) {
        return Some(format!("{h}:{id}"));
    }
    row.pointer("/native/parentThreadId")
        .or_else(|| row.get("parent"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(|id| format!("{harness}:{id}"))
}

#[test]
fn parent_key_prefers_the_recorded_parent_then_the_native_thread() {
    let cases = [
        (json!({"parentSession":{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_1"},"parent":"t"}), Some("claude:session_1")),
        (json!({"native":{"parentThreadId":"t1"}}), Some("codex:t1")),
        (json!({"parent":"t2"}), Some("codex:t2")),
        (json!({"parent":""}), None),
        (json!({}), None),
    ];
    for (row, expected) in cases {
        assert_eq!(parent_key(&row, "codex").as_deref(), expected, "{row}");
    }
}

#[test]
fn source_row_drops_nulls_of_a_registered_only_row() {
    let row = json!({"id":"chatgpt::c1","native":null,"model":null,"cwd":null,"title":null,"status":"unknown"});
    let session = Panel::source_row(&row, "chatgpt", "h1").unwrap();
    assert_ne!(session["title"], "chatgpt::c1");
    assert_eq!(session["status"], "unknown");
    assert_eq!(session["hostId"], "h1");
    for key in ["model", "cwd", "native"] {
        assert!(session.get(key).is_none(), "{key} should be absent: {session}");
    }
}

#[test]
fn owner_requires_exact_registration() {
    let owner = json!({"instance_ref":"a","node_ref":"n","harness":"h","native_session_id":"x"});
    assert!(matches_owner(&owner, ("a", "n", "h"), (None, "h", "x")));
    assert!(!matches_owner(&owner, ("b", "n", "h"), (None, "h", "x")));
    assert!(!matches_owner(
        &owner,
        ("a", "n", "h"),
        (Some("other"), "h", "x")
    ));
}

#[derive(Deserialize)]
struct Filter {
    status: Option<String>,
    harness: Option<String>,
    limit: Option<usize>,
}
async fn list(
    State(panel): State<Panel>,
    Query(filter): Query<Filter>,
) -> Result<Json<Value>, Error> {
    let value = panel.listing().await;
    let mut rows = Vec::new();
    for row in value.rows {
        if filter
            .harness
            .as_ref()
            .is_none_or(|h| row["harness"] == h.as_str())
            && filter
                .status
                .as_ref()
                .is_none_or(|s| row["status"] == s.as_str())
        {
            rows.push(row)
        }
    }
    let total = rows.len();
    rows.truncate(filter.limit.unwrap_or(total));
    Ok(Json(
        json!({"sessions":rows,"total":total,"complete":value.degraded.is_empty(),
            "partial":!value.degraded.is_empty(),"degraded":value.degraded}),
    ))
}

/// The first configured source of `wanted`: each owner profile serves one
/// harness, and the model catalog is per harness, not per default source.
fn source_for_harness<'a>(mut harnesses: impl Iterator<Item = &'a str>, wanted: &str) -> Option<usize> {
    harnesses.position(|h| h == wanted)
}

#[test]
fn models_come_from_the_source_of_the_requested_harness() {
    let sources = ["opencode", "chatgpt", "chatgpt"];
    assert_eq!(source_for_harness(sources.into_iter(), "chatgpt"), Some(1));
    assert_eq!(source_for_harness(sources.into_iter(), "opencode"), Some(0));
    assert_eq!(source_for_harness(sources.into_iter(), "codex"), None);
}

#[derive(Deserialize)]
struct ModelQuery {
    harness: String,
}

async fn models(
    State(panel): State<Panel>,
    Query(query): Query<ModelQuery>,
) -> Result<Json<Value>, Error> {
    let panel = if query.harness == panel.harness {
        panel
    } else {
        let index = source_for_harness(panel.sources.iter().map(|s| s.harness.as_str()), &query.harness)
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "unknown harness"))?;
        let source = &panel.sources[index];
        Panel {
            server: source.server.clone(),
            host: source.host.clone(),
            harness: source.harness.clone(),
            sources: panel.sources.clone(),
        }
    };
    let instances = panel
        .call("discover_instances", json!({"node_ref":panel.host}))
        .await?;
    let mut matching = instances["instances"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["harness"] == panel.harness && i["node_ref"] == panel.host);
    let instance = matching
        .next()
        .and_then(|i| i["instance_ref"].as_str())
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "unknown instance"))?;
    if matching.next().is_some() {
        return Err(error(StatusCode::CONFLICT, "ambiguous instance"));
    }
    Ok(Json(
        panel
            .call("discover_models", json!({"instance_ref":instance}))
            .await?,
    ))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Detail {
    #[serde(alias = "runtimeHostId")]
    host_id: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
    before_message_id: Option<String>,
}
async fn details(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<Detail>,
) -> Result<Json<Value>, Error> {
    if query.cursor.is_some() || query.before_message_id.is_some() {
        return Err(error(
            StatusCode::NOT_IMPLEMENTED,
            "older history unavailable",
        ));
    }
    let (panel, context) = panel
        .target(&harness, query.host_id.as_deref(), &id)
        .await?;
    let page = panel.call("session_list", json!({})).await?;
    let row = page["sessions"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["session_ref"] == context["session_ref"])
        })
        .ok_or_else(|| error(StatusCode::CONFLICT, "unverified session"))?;
    let session = panel.row(row)?;
    let result = panel
        .call(
            "session_messages",
            json!({"session_ref":context["session_ref"]}),
        )
        .await?;
    let messages = result
        .pointer("/page/messages")
        .or_else(|| result.get("messages"))
        .and_then(Value::as_array)
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "invalid messages"))?;
    let start = messages.len().saturating_sub(query.limit.unwrap_or(200));
    let mut messages = messages[start..].to_vec();
    for message in &mut messages {
        if let Some(fields) = message.as_object_mut() {
            fields.entry("parts").or_insert_with(|| json!([]));
        }
    }
    Ok(Json(
        json!({"session":session,"messages":messages,"history":{"source":"native","complete":start==0 && result.pointer("/page/complete")==Some(&Value::Bool(true))}}),
    ))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Message {
    message: String,
    mode: String,
    input_id: String,
    host_id: Option<String>,
    human_requested: bool,
}
fn missing_message_host(sources: usize, host: Option<&str>) -> bool {
    sources > 1 && host.is_none_or(|value| value.trim().is_empty())
}

#[test]
fn multi_source_messages_need_an_explicit_destination() {
    for (count, host, missing) in [
        (1, None, false),
        (2, None, true),
        (2, Some(" "), true),
        (2, Some("secondary"), false),
    ] {
        assert_eq!(missing_message_host(count, host), missing);
    }
}

async fn message(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    axum::Extension(events): axum::Extension<events::Journal>,
    Json(input): Json<Message>,
) -> Result<Json<Value>, Error> {
    if !input.human_requested || input.input_id.trim().is_empty() {
        return Err(error(StatusCode::BAD_REQUEST, "explicit input required"));
    }
    let mode = match input.mode.as_str() {
        "steer" => "current",
        "queue" => "queue",
        _ => return Err(error(StatusCode::BAD_REQUEST, "unknown delivery mode")),
    };
    if missing_message_host(panel.sources.len(), input.host_id.as_deref()) {
        return Err(error(StatusCode::BAD_REQUEST, "explicit host required"));
    }
    let (panel, target) = panel
        .target(&harness, input.host_id.as_deref(), &id)
        .await?;
    let args = json!({
        "session_ref": target["session_ref"],
        "message": input.message,
        "request_key": input.input_id,
        "mode": mode
    });
    let result = panel.call("deliver_message", args).await?;
    if result["outcome"] == "confirmed" {
        events.changed("herder://sessions");
    }
    Ok(Json(
        json!({"ok":true,"inputId":input.input_id,"admitted":result["outcome"]=="confirmed","receipt":result}),
    ))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReceiptQuery {
    input_id: String,
    host_id: Option<String>,
}

async fn message_status(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<ReceiptQuery>,
) -> Result<Json<Value>, Error> {
    let (panel, target) = panel
        .target(&harness, query.host_id.as_deref(), &id)
        .await?;
    let args = json!({
        "session_ref": target["session_ref"],
        "request_key": query.input_id
    });
    let receipt = panel.call("deliver_receipt", args).await?;
    let mut result = json!({"inputId":query.input_id});
    match receipt["state"].as_str() {
        Some("confirmed") => result["admitted"] = json!(true),
        Some("prepared" | "admitted" | "dispatching") => result["pending"] = json!(true),
        Some("rejected") => result["error"] = json!("delivery rejected"),
        _ => result["admissionUnknown"] = json!(true),
    }
    Ok(Json(result))
}
fn workflow_owner_response(result: Result<(), crate::oauth::Denied>) -> Option<Response> {
    result.err().map(crate::oauth::oauth_error)
}

async fn workflow_owner(
    State(oauth): State<Arc<crate::oauth::OAuthService>>,
    request: Request,
    next: Next,
) -> Response {
    if let Some(response) = workflow_owner_response(oauth.check_owner(request.headers()).await) {
        return response;
    }
    next.run(request).await
}

pub fn routes(
    panel: Panel,
    workflow_sso: Option<Arc<crate::oauth::OAuthService>>,
    guard_sessions: bool,
    service_grants: bool,
) -> Router {
    let sessions = Router::new()
        .route("/api/events", get(events::list))
        .route("/api/events/stream", get(events::subscribe))
        .route("/api/fleet/chats", get(chats::list))
        .route("/api/sessions/rescan", post(chats::rescan))
        .route("/api/sessions", get(list))
        .route("/api/sessions/{harness}/{id}/details", get(details))
        .route("/api/sessions/{harness}/{id}/transcript", get(transcript::transcript))
        .route("/api/sessions/{harness}/{id}/message", post(message))
        .route(
            "/api/sessions/{harness}/{id}/message-status",
            get(message_status),
        )
        .merge(active::routes())
        .merge(autopilot::routes())
        .merge(autostart::routes())
        .merge(inspect::routes())
        .merge(attachments::routes())
        .merge(actions::routes());
    let sessions = if guard_sessions {
        sessions.route_layer(middleware::from_fn_with_state(
            workflow_sso.clone().expect("OAuth owner service"),
            workflow_owner,
        ))
    } else {
        sessions
    };
    let readiness = Router::new().route(
        readiness::PATH,
        get(|| async {
            if herder::rag::qdrant_ready().await {
                (StatusCode::OK, Json(json!({"ready":true})))
            } else {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"ready":false})),
                )
            }
        }),
    );
    let readiness = if let Some(oauth) = workflow_sso.clone() {
        readiness.route_layer(middleware::from_fn_with_state((oauth, service_grants), readiness::guard))
    } else {
        readiness
    };
    let workflows = workflows::routes();
    let workflows = if let Some(oauth) = workflow_sso {
        workflows.route_layer(middleware::from_fn_with_state(oauth, workflow_owner))
    } else {
        workflows
    };
    Router::new()
        .merge(readiness)
        .route(
            "/api/rag/settings",
            get(|| async { Json(herder::rag::settings_view()) }),
        )
        .route("/api/rag/search", post(rag::search))
        .route("/api/rag/search/stream", post(rag::subscribe))
        .merge(sessions)
        .route("/api/models", get(models))
        .merge(workflows)
        .layer(axum::Extension(events::Journal::new()))
        .with_state(panel)
}

#[cfg(test)]
mod workflow_access_tests {
    use super::*;

    #[tokio::test]
    async fn workflow_owner_decision_preserves_required_and_unavailable_codes() {
        assert!(workflow_owner_response(Ok(())).is_none());
        for (code, expected) in [
            ("owner_sso_required", StatusCode::UNAUTHORIZED),
            ("owner_sso_unavailable", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let response = workflow_owner_response(Err(crate::oauth::Denied::from(code))).unwrap();
            assert_eq!(response.status(), expected, "{code}");
            let body = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                json!({"error": code})
            );
        }
    }

    #[tokio::test]
    async fn workflow_owner_gate_rejects_anonymous_reads_and_mutations() {
        let directory = tempfile::tempdir().unwrap();
        let service = Arc::new(crate::oauth::OAuthService::new(
            directory.path().join("oauth.json"),
            "https://agent.example".into(),
            "https://agent.example/mcp".into(),
        ));
        let app = Router::new()
            .route(
                "/api/workflows",
                get(|| async { StatusCode::OK }).post(|| async { StatusCode::CREATED }),
            )
            .route_layer(middleware::from_fn_with_state(service, workflow_owner));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/workflows", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(
            client.get(&url).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client.post(&url).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        server.abort();
    }
}
