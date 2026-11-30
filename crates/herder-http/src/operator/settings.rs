use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, Uri, header},
};
use herder::application::settings::indexing;
use serde_json::{Value, json};
use std::path::PathBuf;

pub(super) async fn get(State(path): State<PathBuf>) -> Json<Value> {
    Json(indexing::read(&path))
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

pub(super) async fn set(
    State(path): State<PathBuf>,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !same_origin(&headers) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"Изменение доступно из своего кабинета"})),
        ));
    }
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
