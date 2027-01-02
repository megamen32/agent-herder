use super::{error, C};
use axum::{
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use herder::application::harness_hook::settings;
use serde::Deserialize;
use serde_json::json;
use std::net::SocketAddr;

pub(super) async fn read(State(c): State<C>) -> Response {
    let mut panel = settings::panel(&settings::directory(&c.home));
    panel["machine"] = json!(c.host);
    ([("cache-control", "no-store")], Json(panel)).into_response()
}

#[derive(Deserialize)]
pub(super) struct Change {
    source: String,
    enabled: bool,
}

pub(super) async fn set(
    State(c): State<C>,
    Path(id): Path<String>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(change): Json<Change>,
) -> Response {
    let owner = if headers.contains_key("origin") {
        super::super::same_origin(&headers)
    } else {
        peer.is_some_and(|Extension(ConnectInfo(p))| p.ip().to_canonical().is_loopback())
    };
    if !owner || change.source != "owner" {
        return error(
            StatusCode::FORBIDDEN,
            "Часть хука меняет только владелец панели.",
        );
    }
    match settings::set(&settings::directory(&c.home), &id, change.enabled) {
        Ok(true) => Json(json!({"ok":true,"id":id,"enabled":change.enabled})).into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "Такой части хука нет."),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Не удалось сохранить состояние части хука.",
        ),
    }
}
