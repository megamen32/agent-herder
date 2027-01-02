//! `/api/session-autostart...`: the autostart
//! settings the web UI reads on every page load. Settings persist in
//! `session-autostart.json`, the file the Rust recovery reads. The rules are in
//! `model`, the file edges in `store`.
mod model;
mod store;

use super::Panel;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query},
    response::{IntoResponse, Response},
    routing::get,
};
use model::GlobalPut;
use serde_json::Value;
use std::collections::HashMap;

pub(super) fn routes() -> Router<Panel> {
    Router::new()
        .route("/api/session-autostart", get(global_get).put(global_put))
        .route(
            "/api/session-autostart/harnesses/{harness}",
            get(harness_get).put(harness_put),
        )
        .route(
            "/api/session-autostart/sessions/{harness}/{id}",
            get(session_get).put(session_put).delete(session_delete),
        )
}

/// Runs a settings read or write off the async workers, since a write holds a file lock.
async fn run(job: impl FnOnce() -> Result<Value, model::Failure> + Send + 'static) -> Response {
    let result = match tokio::task::spawn_blocking(job).await {
        Ok(result) => result,
        Err(_) => Err(model::Failure::Unavailable),
    };
    match result {
        Ok(value) => Json(value).into_response(),
        Err(failure) => {
            let (status, body) = model::failure_body(&failure);
            (status, Json(body)).into_response()
        }
    }
}

async fn global_get() -> Response {
    run(|| {
        let loaded = store::load(&store::state_path())?;
        Ok(model::global_view(&loaded.file, loaded.persisted))
    })
    .await
}

async fn global_put(body: Bytes) -> Response {
    run(move || {
        let body = model::parse_json(&body)?;
        let path = store::state_path();
        let saved = match model::parse_global(&body)? {
            GlobalPut::Options(options) => store::update(&path, |file| {
                let previous = file.recover_within_minutes;
                Ok(model::remember_expired(model::set_global(file, &options), previous, store::now_ms()))
            })?,
            GlobalPut::Runtime(runtime) => store::update(&path, |file| {
                let previous = file.recover_within_minutes;
                Ok(model::remember_expired(model::set_runtime(file, &runtime), previous, store::now_ms()))
            })?,
        };
        Ok(model::global_view(&saved, true))
    })
    .await
}

async fn harness_get(Path(harness): Path<String>) -> Response {
    run(move || {
        let harness = model::known_harness(&harness)?;
        let loaded = store::load(&store::state_path())?;
        Ok(model::harness_view(&loaded.file, loaded.persisted, harness))
    })
    .await
}

async fn harness_put(Path(harness): Path<String>, body: Bytes) -> Response {
    let now = store::now_iso();
    run(move || {
        let harness = model::known_harness(&harness)?;
        let change = model::parse_change(&model::parse_json(&body)?, false)?;
        let saved = store::update(&store::state_path(), |file| {
            model::set_harness(file, harness, &change, &now)
        })?;
        Ok(model::harness_view(&saved, true, harness))
    })
    .await
}

async fn session_get(
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let cwd = model::query_cwd(query.get("cwd").map(String::as_str));
    run(move || {
        let target = model::target(&harness, &id, &cwd)?;
        let loaded = store::load(&store::state_path())?;
        Ok(model::session_view(&loaded.file, loaded.persisted, &target))
    })
    .await
}

async fn session_put(Path((harness, id)): Path<(String, String)>, body: Bytes) -> Response {
    let now = store::now_iso();
    run(move || {
        let (cwd, change) = model::parse_session_put(&model::parse_json(&body)?)?;
        let target = model::target(&harness, &id, &cwd)?;
        let saved = store::update(&store::state_path(), |file| {
            model::set_session(file, &target, &change, &now)
        })?;
        Ok(model::session_view(&saved, true, &target))
    })
    .await
}

async fn session_delete(
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let cwd = model::query_cwd(query.get("cwd").map(String::as_str));
    run(move || {
        let target = model::target(&harness, &id, &cwd)?;
        let saved = store::update(&store::state_path(), |file| {
            Ok(model::delete_session(file, &target))
        })?;
        Ok(model::session_view(&saved, true, &target))
    })
    .await
}
