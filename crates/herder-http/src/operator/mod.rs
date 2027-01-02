//! Mount only inside the authenticated local owner cabinet.
mod adapter_listing;
mod automation;
mod claude_signin;
mod common;
mod connection_settings;
pub(crate) use connection_settings::McpAddresses;
mod connections;
mod diagnostics;
pub(crate) use diagnostics::{LEASE_TOOL, local_lease_status};
mod document;
pub(crate) mod extensions;
mod hooks;
mod jobs;
mod settings;
mod worker_models;
use axum::{
    Json, Router,
    extract::Request,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use std::path::PathBuf;

use herder::application::coordination::channel_store::ChannelStore;
use herder_http::primary::Primary;

pub fn routes(
    home: PathBuf,
    host: String,
    server: Primary,
    harness: String,
    sso: Option<std::sync::Arc<crate::oauth::OAuthService>>,
    fleet: std::sync::Arc<crate::fleet_api::Fleet>,
    mcp: McpAddresses,
) -> Router {
    let indexing_path = std::env::var_os("AGENT_HERDER_INDEXING_SETTINGS")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state/agent-herder/indexing-settings.json"));
    Router::new()
        .route(
            "/api/settings/background-indexing",
            get(settings::get).put(settings::set),
        )
        .with_state(indexing_path)
        .merge(
            Router::new()
                .route(
                    "/api/settings/deepseek-pace",
                    get(settings::pace_get).put(settings::pace_set),
                )
                .with_state(herder::adapters::deepseek::pace::settings(&home)),
        )
        .merge(worker_models::routes(ChannelStore::from_env(), server.clone()))
        .merge(automation::routes(
            home.clone(),
            host.clone(),
            server.clone(),
            harness,
        ))
        .merge(claude_signin::routes(
            herder::adapters::claude::signin::Signins::new(
                herder::adapters::claude::signin::Settings::from_env(),
            ),
            sso.clone(),
        ))
        .merge(connection_settings::routes(home.clone(), host.clone(), mcp))
        .merge(hooks::routes(home.clone(), host.clone()))
        .merge(jobs::routes(home.clone(), host.clone(), server.clone()))
        .merge(document::routes(home.clone(), host.clone()))
        .merge(common::routes(home.clone(), host.clone()))
        .merge(connections::routes(
            home.clone(),
            host.clone(),
            server.clone(),
        ))
        .merge(diagnostics::routes(home, host, server))
        .merge(extensions::routes(fleet, sso))
        .layer(middleware::from_fn(mutation_origin))
}

fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<Uri>().ok())
    else {
        return false;
    };
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    origin
        .authority()
        .is_some_and(|a| a.as_str().eq_ignore_ascii_case(host))
        && (origin.scheme_str() == Some("https")
            || (origin.scheme_str() == Some("http")
                && matches!(origin.host(), Some("localhost" | "127.0.0.1" | "[::1]"))))
}

async fn mutation_origin(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let requires_origin = path == "/api/settings"
        || path.starts_with("/api/settings/")
        || path == "/api/mcp-connection"
        || path == "/api/extensions/switch";
    let native_runtime_write = path == "/api/harness-runtime"
        && !request.headers().contains_key(header::ORIGIN)
        && !request
            .extensions()
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .is_some_and(|peer| peer.0.ip().to_canonical().is_loopback());
    if matches!(
        *request.method(),
        Method::PUT | Method::POST | Method::PATCH | Method::DELETE
    ) && ((requires_origin && !same_origin(request.headers())) || native_runtime_write)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"ok":false,"error":"Изменение доступно из своего кабинета"})),
        )
            .into_response();
    }
    next.run(request).await
}
