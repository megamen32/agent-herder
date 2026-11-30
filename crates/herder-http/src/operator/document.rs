mod catalog;
mod change;
mod legacy;
mod store;
mod view;

use axum::{
    Json, Router,
    extract::{Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf};
pub(super) use store::Document;

/// The caller holds this file over its entire read-modify-write operation.
pub(super) fn lock_and_recover(home: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::{
        fs::{self, DirBuilder, OpenOptions},
        os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    };
    let dir = home.join(".local/state/agent-herder/settings");
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let path = dir.join(".document.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)?;
    let meta = lock.metadata()?;
    let named = fs::symlink_metadata(&path)?;
    if !named.is_file()
        || meta.ino() != named.ino()
        || meta.dev() != named.dev()
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
        || meta.uid() != fs::metadata(home)?.uid()
    {
        return Err(std::io::Error::other("invalid settings lock"));
    }
    lock.lock()?;
    store::Document::finish(home)?;
    Ok(lock)
}

pub(super) fn routes(home: PathBuf, host: String) -> Router {
    let _ = STARTED.get_or_init(std::time::SystemTime::now);
    Router::new()
        .route("/api/settings", get(read).put(update))
        .route("/api/settings/audit", get(audit))
        .route("/api/settings/rollback", post(rollback))
        .with_state((home, host))
}

static STARTED: std::sync::OnceLock<std::time::SystemTime> = std::sync::OnceLock::new();

type Context = (PathBuf, String);
type Failure = (StatusCode, Json<Value>);
type Result<T> = std::result::Result<T, Failure>;
fn bad() -> Failure {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"ok":false,"error":"Недопустимое изменение настроек"})),
    )
}
fn storage() -> Failure {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"ok":false,"error":"Хранилище настроек недоступно"})),
    )
}

async fn run(
    ctx: Context,
    op: impl FnOnce(&mut Document) -> Result<Value> + Send + 'static,
) -> Result<Json<Value>> {
    tokio::task::spawn_blocking(move || op(&mut Document::open(ctx.0, ctx.1)?).map(Json))
        .await
        .map_err(|_| storage())?
}
async fn read(State(ctx): State<Context>) -> Result<Json<Value>> {
    run(ctx, |d| d.view()).await
}
async fn audit(
    State(ctx): State<Context>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Json<Value>> {
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(100)
        .clamp(1, 500) as usize;
    run(ctx, move |d| {
        Ok(json!({"ok":true,"actor":"owner","records":d.audit(limit)?}))
    })
    .await
}
async fn update(
    State(ctx): State<Context>,
    headers: HeaderMap,
    body: std::result::Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>> {
    let Json(body) = body.map_err(|_| bad())?;
    run(ctx,move |d|{
        let view=d.view()?;
        let expected=headers.get("if-match").and_then(|s|s.to_str().ok()).map(str::trim);
        let Some(expected)=expected else {return Err((StatusCode::PRECONDITION_REQUIRED,Json(json!({"ok":false,"code":"precondition_required","error":"Требуется If-Match","current":{"etag":view["etag"]}}))))};
        if Some(expected.trim_start_matches("W/").trim_matches('"'))!=view["etag"].as_str(){
            let mut difference=vec![];
            for r in view["records"].as_array().into_iter().flatten(){
                let id=r["id"].as_str().unwrap_or_default();
                if let Some(base)=body["baseVersion"].get(id) && base!=&r["desired"]["desired_revision"] {
                    let (entity,key)=id.split_once('/').unwrap_or(("",id));
                    difference.push(json!({"id":id,"key":key,"entity":entity,"baseVersion":base,"currentVersion":r["desired"]["desired_revision"],"changedBy":r["changedBy"],"changedAt":r["changedAt"]}));
                }
            }
            return Err((StatusCode::PRECONDITION_FAILED,Json(json!({"ok":false,"code":"version_conflict","error":"Версия настроек изменилась","current":{"etag":view["etag"],"records":view["records"]},"difference":difference}))))
        }
        d.update(body)
    }).await
}
async fn rollback(
    State(ctx): State<Context>,
    headers: HeaderMap,
    body: std::result::Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>> {
    let Json(body) = body.map_err(|_| bad())?;
    let tag = headers
        .get("if-match")
        .map(|v| v.to_str().map_err(|_| bad()))
        .transpose()?
        .map(|s| {
            s.trim()
                .trim_start_matches("W/")
                .trim_matches('"')
                .to_owned()
        });
    run(ctx, move |d| d.rollback(body, tag.as_deref())).await
}
