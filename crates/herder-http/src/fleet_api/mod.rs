//! Fleet cabinet routes mounted inside the owner's authenticated router.
use axum::{
    Router,
    http::{StatusCode, header},
    routing::get,
};

pub fn routes() -> Router {
    Router::new().route(
        "/api/fleet/access",
        get(|| async {
            (
                StatusCode::NO_CONTENT,
                [(header::CACHE_CONTROL, "no-store")],
            )
        }),
    )
}

use axum::{
    Json,
    extract::{Query, State},
    response::Response,
};
use herder::application::fleet::{browser_scope, project_session, session_page, unavailable_page};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

pub fn cabinet(fleet: Arc<Fleet>) -> Router {
    routes()
        .merge(
            Router::new()
                .route("/api/fleet/hosts", get(|s, q| directory(s, q, Chats::None)))
                .route("/api/fleet/inventory", get(|s, q| directory(s, q, Chats::Page)))
                .route("/api/fleet/sessions", get(sessions))
                .route("/api/fleet/create", axum::routing::post(create))
                .route("/api/fleet/session", get(session_details))
                .route("/api/fleet/control", get(read_control).post(write_control))
                .with_state(fleet),
        )
        .layer(axum::middleware::map_response(
            |mut result: Response| async move {
                result.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
                result
            },
        ))
}

/// Independent of peer discovery: the browser must not use a previous profile
/// or a read-only panel login as proof of the current cache owner.
pub(crate) fn cache_identity(fleet: Arc<Fleet>, sso: Arc<crate::oauth::OAuthService>) -> Router {
    use axum::{http::HeaderMap, response::IntoResponse};

    Router::new().route(
        "/api/fleet/cache-identity",
        get(move |headers: HeaderMap| {
            let fleet = fleet.clone();
            let sso = sso.clone();
            async move {
                let response = match sso.verified_owner(&headers).await {
                    Ok(owner) => {
                        let profile = browser_scope(&fleet.profile, &fleet.principal);
                        Json(json!({
                            "scope": browser_scope(&profile, &owner),
                            "localHostId": fleet.local_host,
                        }))
                        .into_response()
                    }
                    Err(failure) => crate::oauth::oauth_error(failure),
                };
                ([(header::CACHE_CONTROL, "no-store")], response)
            }
        }),
    )
}

mod control;
mod create_session;
mod fleet;
mod listing;
mod neighbours;
mod peer;
mod read_deadline;
mod session_ops;
mod types;

#[cfg(test)]
mod flat_retry_tests;
#[cfg(test)]
mod tests;

pub use types::{Fleet, Peer, Reply};
use control::*;
use create_session::*;
use listing::*;
use session_ops::*;
use types::*;
