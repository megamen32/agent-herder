//! The owner's lists of models by the size of an item, common and by project.
use axum::{
    Extension, Json, Router,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
    routing::get,
};
use herder::application::coordination::{
    channel_store::ChannelStore,
    worker_models::{WorkerModels, file},
};
use herder::application::model_quotas::{model_plan, read_plans};
use serde_json::{Value, json};
use std::{sync::Arc, time::{Duration, Instant, SystemTime}};
use tokio::sync::Mutex;

type Cache = Arc<Mutex<Option<(Instant, String, Value)>>>;

type Store = Option<ChannelStore>;
type Answer = Result<Json<Value>, (StatusCode, Json<Value>)>;

pub(super) fn routes(store: Store) -> Router {
    Router::new()
        .route("/api/settings/worker-models", get(read).put(write))
        .route(
            "/api/settings/worker-models/limits",
            get(limits).layer(Extension(Cache::default())),
        )
        .with_state(store)
}

fn unavailable() -> (StatusCode, Json<Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error":"Настройка моделей недоступна."})),
    )
}

async fn read(State(store): State<Store>) -> Answer {
    let store = store.ok_or_else(unavailable)?;
    let (models, problem) = file::read(&store);
    let known = herder::application::coordination::hand_out::known_projects(&store, &models).map_err(|_| unavailable())?;
    Ok(Json(json!({"models": models, "problem": problem, "knownProjects": known})))
}

async fn limits(State(store): State<Store>, Extension(cache): Extension<Cache>) -> Answer {
    let (models, _) = file::read(&store.ok_or_else(unavailable)?);
    // Share one refresh across callers, but apply edits to places immediately.
    let mut snapshot = cache.lock().await;
    if snapshot.as_ref().is_none_or(|(at, _, _)| at.elapsed() >= Duration::from_secs(60)) {
        let plans = read_plans(Duration::from_secs(10)).await;
        let now: chrono::DateTime<chrono::Utc> = SystemTime::now().into();
        *snapshot = Some((Instant::now(), now.to_rfc3339(), plans));
    }
    let (_, checked_at, plans) = snapshot.as_ref().unwrap();
    let mut limits = json!({});
    for (name, place) in models.places {
        if let Some(limit) = place.model.as_deref().and_then(|model| model_limit(model, plans)) {
            limits[name] = limit;
        }
    }
    Ok(Json(json!({"limits": limits, "checkedAt": checked_at})))
}

fn model_limit(model: &str, plans: &Value) -> Option<Value> {
    let provider = model_plan(model);
    let plan = plans.as_array()?.iter().find(|p| p["provider"] == provider)?;
    let windows = plan["windows"].as_array().filter(|w| !w.is_empty())
        .or_else(|| plan["pool"]["windows"].as_array())?;
    let (used, name, window) = windows.iter().filter_map(|w| {
        let used = w["used_percent"].as_f64()?;
        let name = match w["limit_window_seconds"].as_u64() {
            Some(604_800) => "weekly",
            Some(18_000) => "session",
            _ => match w["window"].as_str()? {
                "interval" => "session",
                name => name,
            },
        };
        Some((used, name, w))
    }).max_by(|a, b| a.0.total_cmp(&b.0))?;
    Some(json!({"remainingPercent": 100.0 - used, "window": name, "resetAt": window["reset_at"]}))
}

#[test]
fn tightest_plan_window_by_model() {
    let plans = json!([
        {"provider":"glm","windows":[{"window":"session","used_percent":1},
            {"window":"weekly","used_percent":47.5,"remaining_sum_percent":105,"accounts":2}]},
        {"provider":"minimax","windows":[{"window":"weekly","used_percent":44},
            {"window":"session","used_percent":6}]},
        {"provider":"codex","windows":[{"window":"primary_window","limit_window_seconds":604800,
            "used_percent":4,"reset_at":1799020972}]}
    ]);
    for (model, left) in [("zai-coding-plan/glm", 52.5), ("minimax-coding-plan/m", 56.0),
        ("opencodex/luna", 96.0)] {
        let limit = model_limit(model, &plans).unwrap();
        assert_eq!(limit["remainingPercent"], left);
        assert_eq!(limit["window"], "weekly");
    }
    assert_eq!(model_limit("opencodex/luna", &plans).unwrap()["resetAt"], 1799020972);
    let short = json!([{"provider":"codex","windows":[{"window":"primary_window",
        "limit_window_seconds":18000,"used_percent":5}]}]);
    assert_eq!(model_limit("opencodex/luna", &short).unwrap()["window"], "session");
    assert!(model_limit("unknown/dot", &plans).is_none());
    assert!(model_limit("zai/glm", &short).is_none());
    let claude = json!([{"provider":"claude","windows":[{"window":"weekly","used_percent":75,"reset_at":42}]}]);
    for model in ["opus", "haiku", "sonnet", "claude-opus-4-6"] {
        assert_eq!(model_limit(model, &claude).unwrap(), json!({"remainingPercent":25.0,"window":"weekly","resetAt":42}));
    }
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
