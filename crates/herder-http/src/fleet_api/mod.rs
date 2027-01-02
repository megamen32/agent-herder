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

mod control;
mod create_session;
mod fleet;
mod listing;
mod neighbours;
mod peer;
mod read_deadline;
mod session_ops;
mod types;
mod versions;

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
