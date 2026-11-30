//! Mount only inside the authenticated local owner cabinet.
mod settings;
use axum::{
    Json, Router,
    extract::Request,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use std::path::PathBuf;

pub fn routes(indexing_path: PathBuf) -> Router {
    Router::new()
        .route(
            "/api/settings/background-indexing",
            get(settings::get).put(settings::set),
        )
        .with_state(indexing_path)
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
    if matches!(
        *request.method(),
        Method::PUT | Method::POST | Method::PATCH | Method::DELETE
    ) && !same_origin(request.headers())
    {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"ok":false,"error":"Изменение доступно из своего кабинета"})),
        )
            .into_response();
    }
    next.run(request).await
}
