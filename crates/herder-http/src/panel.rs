#[cfg(test)]
mod capacity_integration;
mod account_names;
mod active;
mod autopilot;
mod autostart;
pub(crate) mod busy;
mod actions;
pub(crate) mod attachments;
#[cfg(test)]
mod attachment_delivery_tests;
mod chats;
pub(crate) mod listing;
mod job_costs;
mod session_filter;
mod session_stop_read;
pub(crate) use session_stop_read::SessionStopRead;
mod neighbour_rows;
#[cfg(test)]
mod listing_integration;
pub use listing::{Source, Sources, matches_owner};
#[cfg(test)]
pub use listing::fixed_sources;
mod disks;
mod events;
mod inspect;
mod progress;
pub use progress::routes as progress_routes;
mod rag;
mod readiness;
mod reference;
mod transcript;
mod workflows;
pub(crate) mod human_questions;
mod human_question_push;
pub use human_question_push::routes as question_push_routes;
pub(crate) mod human_question_mcp;
pub(crate) mod owner_notices;

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use herder::{mcp::catalog};
use herder_http::primary::Primary;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone)]
pub struct Panel {
    pub sources: Sources,
    pub server: Primary,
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
        // Who started it is herder's answer, not the harness's: keep it beside the native fields.
        native.insert(
            "startedBy".into(),
            herder::application::started_by::listing_answer(row),
        );
        native.insert("harness".into(), json!(harness));
        native.insert("hostId".into(), json!(host));
        if let Some(parent) = parent_key(row, harness) {
            let meta = native.entry("meta").or_insert_with(|| json!({}));
            if let Some(fields) = meta.as_object_mut() {
                fields.insert("parentSessionKey".into(), json!(parent));
            }
        }
        session_filter::project_human_stop(&mut native, row.pointer("/human_stop/held").and_then(Value::as_bool));
        native.entry("title").or_insert(json!(id));
        native.entry("status").or_insert(json!("unknown"));
        let mut row = Value::Object(native);
        row["link"] = json!(herder::session_link::inventory_link(&row));
        Ok(row)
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
        let sources = self.sources();
        let source = sources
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
            server: source.server.clone().into(),
            host: source.host.clone(),
            harness: source.harness.clone(),
            sources: self.sources.clone(),
        };
        Ok((panel, mapping))
    }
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
    assert_eq!(session["title"], "chatgpt::c1");
    assert_eq!(session["status"], "unknown");
    assert_eq!(session["hostId"], "h1");
    for key in ["model", "cwd", "native"] {
        assert!(session.get(key).is_none(), "{key} should be absent: {session}");
    }
}

#[test]
fn source_row_keeps_who_started_the_session() {
    let row = json!({"id":"s1","native":{"id":"s1","title":"t"},"startedBy":{"by":"agent","reason":"workflow"}});
    let session = Panel::source_row(&row, "opencode", "h1").unwrap();
    assert_eq!(session["startedBy"], json!({"by":"agent","reason":"workflow"}));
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

async fn list(
    State(panel): State<Panel>,
    Query(filter): Query<session_filter::Filter>,
) -> Result<Json<Value>, Error> {
    Ok(Json(session_filter::project(panel.listing().await, &filter)))
}

async fn resources(State(panel): State<Panel>) -> Result<Json<Value>, Error> {
    Ok(Json(panel.call("resource_status", json!({})).await?))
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
        let sources = panel.sources();
        let index = source_for_harness(sources.iter().map(|s| s.harness.as_str()), &query.harness)
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "unknown harness"))?;
        let source = &sources[index];
        Panel {
            server: source.server.clone().into(),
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
    model_pages::for_panel(&panel, instance).await.map(Json)
}
mod model_pages;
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
    let (result, attachment_delivery) = tokio::join!(
        panel.call("session_messages", json!({"session_ref":context["session_ref"]})),
        attachments::detail_view(&panel, &harness, &id, &context, &session),
    );
    let result = result?;
    let messages = result
        .pointer("/page/messages")
        .or_else(|| result.get("messages"))
        .and_then(Value::as_array)
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "invalid messages"))?;
    let start = messages.len().saturating_sub(query.limit.unwrap_or(200));
    let messages: Vec<_> = messages[start..].iter().map(herder_http::history::displayed).collect();
    let source = if result.pointer("/page/draft_history_unknown")==Some(&Value::Bool(true)) && messages.is_empty() { "unknown-draft" } else { "native" };
    Ok(Json(
        json!({"session":session,"messages":messages,"attachmentDelivery":attachment_delivery,"history":{"source":source,"complete":source!="unknown-draft" && start==0 && result.pointer("/page/complete")==Some(&Value::Bool(true))}}),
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
    attachment_ids: Option<Vec<String>>,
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
    axum::Extension(dir): axum::Extension<attachments::Directory>,
    Json(input): Json<Message>,
) -> Result<Json<Value>, Error> {
    if !input.human_requested || input.input_id.trim().is_empty() {
        return Err(error(StatusCode::BAD_REQUEST, "explicit input required"));
    }
    let ids = attachments::validate_ids(input.attachment_ids.as_deref())?;
    let mode = match input.mode.as_str() {
        "steer" => "current",
        "queue" => "queue",
        _ => return Err(error(StatusCode::BAD_REQUEST, "unknown delivery mode")),
    };
    if missing_message_host(panel.sources().len(), input.host_id.as_deref()) || (ids.is_some() && input.host_id.as_deref().is_none_or(|host|host.trim().is_empty())) {
        return Err(error(StatusCode::BAD_REQUEST, "explicit host required"));
    }
    let (panel, target) = panel
        .target(&harness, input.host_id.as_deref(), &id)
        .await?;
    let mut args = json!({
        "session_ref": target["session_ref"],
        "message": input.message,
        "request_key": input.input_id,
        "mode": mode
    });
    if let Some(ids) = ids {
        args["attachments"] = json!(attachments::resolve_files(&panel,&harness,&id,&target,dir,ids).await?);
    }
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

/// The one sign-in besides the owner's that may look at the panel, and only look.
fn panel_reader<'a>(method: &axum::http::Method, configured: Option<&'a str>) -> Option<&'a str> {
    configured.filter(|name| !name.trim().is_empty() && method.is_safe())
}

async fn workflow_owner(
    State(oauth): State<Arc<crate::oauth::OAuthService>>,
    request: Request,
    next: Next,
) -> Response {
    let reader = std::env::var("AGENT_HERDER_SSO_READER").ok();
    let admitted = oauth.check_panel(request.headers(), panel_reader(request.method(), reader.as_deref()));
    if let Some(response) = workflow_owner_response(admitted.await) {
        return response;
    }
    next.run(request).await
}

/// Private questions and disk paths never inherit the panel's delegated reader.
pub(super) async fn human_question_owner(
    State(oauth): State<Arc<crate::oauth::OAuthService>>,
    request: Request,
    next: Next,
) -> Response {
    if let Some(response)=workflow_owner_response(oauth.check_panel(request.headers(),None).await) {
        return response;
    }
    next.run(request).await
}

pub fn routes(
    panel: Panel,
    workflow_sso: Option<Arc<crate::oauth::OAuthService>>,
    guard_sessions: bool,
    service_grants: bool,
    local_workflow_rest: bool,
) -> Router {
    let mut workflows = workflows::routes();
    // The local-only exception is for workflow REST, not private questions,
    // readiness or the fleet session sign-in.
    if !local_workflow_rest && let Some(oauth) = workflow_sso.clone() {
        workflows = workflows.route_layer(middleware::from_fn_with_state(oauth, workflow_owner));
    }
    let workflows = workflows.with_state(panel.clone());
    routes_with_store(panel, workflow_sso, guard_sessions, service_grants, attachments::directory())
        .merge(workflows)
}
fn routes_with_store(panel:Panel,workflow_sso:Option<Arc<crate::oauth::OAuthService>>,guard_sessions:bool,service_grants:bool,dir:attachments::Directory) -> Router {
    let sessions = Router::new()
        .route(
            "/api/rag/settings",
            get(|| async { Json(herder::rag::settings_view()) }),
        )
        .route("/api/rag/search", post(rag::search))
        .route("/api/rag/search/stream", post(rag::subscribe))
        .route("/api/events", get(events::list))
        .route("/api/events/stream", get(events::subscribe))
        .route("/api/fleet/chats", get(chats::list))
        .route("/api/sessions/rescan", post(chats::rescan))
        .route("/api/sessions", get(list))
        .route("/api/resources", get(resources))
        .route("/api/job-costs", get(job_costs::read))
        .route("/api/session-reference/{reference}", get(reference::get))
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
    let questions = human_questions::routes().merge(account_names::routes());
    let questions = if let Some(oauth)=workflow_sso.clone() {
        questions.route_layer(middleware::from_fn_with_state(oauth,human_question_owner))
    } else { questions };
    let disks = disks::routes(panel.clone(), workflow_sso);
    Router::new()
        .merge(readiness)
        .merge(sessions)
        .route("/api/models", get(models))
        .merge(questions)
        .layer(axum::Extension(events::Journal::new()))
        .layer(axum::Extension(dir))
        .with_state(panel)
        .merge(disks)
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

    #[test]
    fn panel_reader_is_named_and_only_reads() {
        use axum::http::Method;
        for (method, configured, expected) in [
            (Method::GET, Some("agent-qa"), Some("agent-qa")),
            (Method::HEAD, Some("agent-qa"), Some("agent-qa")),
            (Method::POST, Some("agent-qa"), None),
            (Method::DELETE, Some("agent-qa"), None),
            (Method::GET, None, None),
            (Method::GET, Some(" "), None),
        ] {
            assert_eq!(panel_reader(&method, configured), expected, "{method} {configured:?}");
        }
    }

    #[tokio::test]
    async fn semantic_and_exact_search_share_the_owner_session_gate() {
        let dir = tempfile::tempdir().unwrap();
        let service = Arc::new(crate::oauth::OAuthService::new(
            dir.path().join("oauth.json"),
            "https://agent.example".into(),
            "https://agent.example/mcp".into(),
        ));
        let panel = Panel {
            sources: fixed_sources(vec![]),
            server: Primary::live(|| panic!("unadmitted search reached the owner")),
            harness: "fixture".into(),
            host: "fixture-node".into(),
        };
        let app = routes_with_store(panel, Some(service), true, false, attachments::Directory(None));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for path in ["/api/rag/search", "/api/rag/search/stream"] {
            for mode in ["exact", "semantic", "hybrid"] {
                let response = client.post(format!("{base}{path}"))
                    .json(&json!({"query":"fixture","mode":mode})).send().await.unwrap();
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path} {mode}");
            }
        }
        let response = client.get(format!("{base}/api/rag/settings")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        server.abort();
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

#[test]
fn source_row_defaults_to_unknown_when_a_legacy_source_has_no_attribution() {
    let row = json!({"id":"legacy","native":{"id":"legacy","title":"A chat"}});
    let session = Panel::source_row(&row, "opencode", "h1").unwrap();
    assert_eq!(session["startedBy"], json!({"by":"unknown","reason":"unknown"}));
}
