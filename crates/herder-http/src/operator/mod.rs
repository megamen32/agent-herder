//! Mount only inside the authenticated local owner cabinet.
mod settings;
use axum::{Router, routing::get};
use std::path::PathBuf;

pub fn routes(indexing_path: PathBuf) -> Router {
    Router::new()
        .route(
            "/api/settings/background-indexing",
            get(settings::get).put(settings::set),
        )
        .with_state(indexing_path)
}
