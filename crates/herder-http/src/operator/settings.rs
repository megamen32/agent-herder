use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use herder::application::settings::indexing;
use serde_json::{Value, json};
use std::path::PathBuf;
use herder::adapters::deepseek::pace;

pub(super) async fn pace_get(State(path): State<PathBuf>) -> Result<Json<pace::Limits>, StatusCode> {
    pace::read(&path).map(Json).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

pub(super) async fn pace_set(State(path): State<PathBuf>, Json(value): Json<pace::Limits>) -> Result<Json<pace::Limits>, StatusCode> {
    pace::save(&path, &value).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(value))
}

pub(super) async fn get(State(path): State<PathBuf>) -> Json<Value> {
    Json(indexing::read(&path))
}

pub(super) async fn set(
    State(path): State<PathBuf>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let enabled = body
        .ok()
        .and_then(|body| body["enabled"].as_bool())
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"enabled должен быть true или false."})),
            )
        })?;
    indexing::set(&path, enabled).map(Json).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"Запись настройки недоступна."})),
        )
    })
}
