//! The owner's lists of models by the size of an item, common and by project.
use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
    routing::get,
};
use herder::application::coordination::{
    channel_store::ChannelStore,
    worker_models::{WorkerModels, file},
};
use serde_json::{Value, json};

type Store = Option<ChannelStore>;
type Answer = Result<Json<Value>, (StatusCode, Json<Value>)>;

pub(super) fn routes(store: Store) -> Router {
    Router::new()
        .route("/api/settings/worker-models", get(read).put(write))
        .with_state(store)
}

fn unavailable() -> (StatusCode, Json<Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error":"Настройка моделей недоступна."})),
    )
}

async fn read(State(store): State<Store>) -> Answer {
    let (models, problem) = file::read(&store.ok_or_else(unavailable)?);
    Ok(Json(json!({"models": models, "problem": problem})))
}

async fn write(
    State(store): State<Store>,
    body: Result<Json<WorkerModels>, JsonRejection>,
) -> Answer {
    let Json(models) = body.map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("Настройка моделей не разобрана: {error}")})),
        )
    })?;
    let models = file::write(&store.ok_or_else(unavailable)?, models).map_err(|_| unavailable())?;
    Ok(Json(json!({"models": models, "problem": null})))
}
