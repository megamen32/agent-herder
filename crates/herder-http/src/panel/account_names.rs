//! Whose account is whose, for the owner alone: the only place that tells
//! e-mails, so it stands behind the owner's own sign-in, not the reader's.
use super::{Error, Panel, error};
use axum::{Json, Router, http::StatusCode, routing::get};
use herder::application::{
    account_names::{load, update, with_alias},
    coordination::{channel_store::ChannelStore, limit_board, worker_limits, worker_models::file},
    limit_history,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

fn broken() -> Error {
    error(StatusCode::INTERNAL_SERVER_ERROR, "account_names_unavailable")
}

fn place() -> Result<(ChannelStore, PathBuf), Error> {
    let store = ChannelStore::from_env().ok_or_else(broken)?;
    let state = store.root().parent().ok_or_else(broken)?.to_owned();
    Ok((store, state))
}

async fn read() -> Result<Json<Value>, Error> {
    let (store, state) = place()?;
    let (models, _) = file::read(&store);
    let plans = worker_limits::snapshot(store.root(), &models).await["plans"].take();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    tokio::task::spawn_blocking(move || Json(json!({"accounts": limit_board::accounts(&plans, &limit_history::account_names(&state), &load(&state), now)})))
        .await
        .map_err(|_| broken())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Alias {
    id: String,
    alias: String,
}

async fn write(Json(wish): Json<Alias>) -> Result<Json<Value>, Error> {
    let (_, state) = place()?;
    tokio::task::spawn_blocking(move || update(&state, |names| with_alias(names, &wish.id, &wish.alias).map(Some)))
        .await
        .map_err(|_| broken())?
        .map_err(|_| broken())?
        .map_err(|refused| error(StatusCode::BAD_REQUEST, refused))?;
    Ok(Json(json!({"ok": true})))
}

pub(super) fn routes() -> Router<Panel> {
    Router::new().route("/api/account-names", get(read).put(write))
}
