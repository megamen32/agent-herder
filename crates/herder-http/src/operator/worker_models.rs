//! The owner's lists of models by the size of an item, common and by project.
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    routing::{get, put},
    Json, Router,
};
use herder::application::{
    account_names,
    coordination::{
        channel_store::ChannelStore,
        limit_board, quota_targets::{Change, Targets}, worker_limits,
        worker_models::{file, strength, WorkerModels},
    },
    limit_history,
};
use serde_json::{json, Value};

type Store = Option<ChannelStore>;
type Answer = Result<Json<Value>, (StatusCode, Json<Value>)>;

pub(super) fn routes(store: Store) -> Router {
    if let Some(store) = &store {
        let initial_problem = herder::adapters::worker_accounts::initialize(store)
            .err()
            .map(|error| error.to_string());
        if let Some(problem) = &initial_problem {
            eprintln!("worker account configuration: {problem}");
        }
        let store = store.clone();
        std::thread::spawn(move || {
            let mut previous = initial_problem;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(180));
                let current = herder::adapters::worker_accounts::refresh(&store);
                if current.is_some() && current != previous {
                    eprintln!(
                        "worker account configuration: {}",
                        current.as_deref().unwrap_or_default()
                    );
                }
                previous = current;
            }
        });
    }
    Router::new()
        .route("/api/settings/worker-models", get(read).put(write))
        .route("/api/settings/worker-models/limits", get(limits))
        .route("/api/settings/worker-models/subscriptions", get(subscriptions))
        .route("/api/settings/worker-models/lessons", get(lessons))
        .route("/api/settings/worker-models/quota-target", put(write_target))
        .with_state(store)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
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
    let known = herder::application::coordination::hand_out::known_projects(&store, &models)
        .map_err(|_| unavailable())?;
    Ok(Json(
        json!({"models": models, "problem": problem, "knownProjects": known}),
    ))
}

async fn limits(State(store): State<Store>) -> Answer {
    let store = store.ok_or_else(unavailable)?;
    let (models, _) = file::read(&store);
    let snapshot = worker_limits::snapshot(store.root(), &models).await;
    let (root, draft) = (store.root().to_owned(), models.clone());
    let strength = tokio::task::spawn_blocking(move || strength::read(&root, &draft))
        .await
        .unwrap_or_default();
    let now = unix_now();
    let mut limits = json!({});
    for (name, model) in herder::application::coordination::worker_models::variants(&models) {
        if let Some(limit) = snapshot["limits"].get(&model) {
            let mut limit = limit.clone();
            if let (Some(left), Some(weight)) = (
                limit["remainingPercent"].as_f64(),
                limit["windowSize"].as_f64(),
            ) {
                limit["remainingPercent"] = json!(left / weight);
            }
            limit_board::with_account_marks(&mut limit, now);
            if let Some((alias, _)) = name.split_once('/') {
                limits[format!("{alias}/")] = limit.clone();
            }
            limits[name] = limit;
        }
    }
    Ok(Json(
        json!({"limits":limits,"strength":strength,"checkedAt":snapshot["checkedAt"]}),
    ))
}

/// Every subscription with one bar per window for the page «Лимиты». Plans
/// are read at most every 3 minutes: the cached snapshot serves in between.
async fn subscriptions(State(store): State<Store>) -> Answer {
    let store = store.ok_or_else(unavailable)?;
    let (models, _) = file::read(&store);
    let snapshot = worker_limits::snapshot(store.root(), &models).await;
    let now = unix_now();
    let state = store.root().parent().unwrap_or(store.root()).to_owned();
    let root = store.root().to_owned();
    let (names, own, targets) = tokio::task::spawn_blocking(move || {
        let targets = Targets::read(&root).map_err(|error| eprintln!("weekly targets unavailable: {error}")).ok();
        (limit_history::account_names(&state), account_names::load(&state), targets)
    })
        .await
        .unwrap_or_default();
    let mut board = limit_board::board_with_targets(&snapshot["plans"], &snapshot["limits"],
        &models.account_plans, &names, &own, now, &snapshot["modelRates"], &snapshot["readWeekly"], targets.as_ref().map(|settings| (settings, &snapshot["quotaWeeks"])));
    board["checkedAt"] = snapshot["checkedAt"].clone();
    board["modelRates"] = limit_board::named_rates(snapshot["modelRates"].clone(), &board["subscriptions"]);
    Ok(Json(board))
}

async fn write_target(State(store): State<Store>, Json(change): Json<Change>) -> Answer {
    let store = store.ok_or_else(unavailable)?;
    // Turning off a target must not depend on getting a response from a provider.
    let read = if matches!(&change, Change::Set { .. }) {
        let (models, _) = file::read(&store);
        worker_limits::snapshot(store.root(), &models).await["quotaWeeks"].take()
    } else {
        Value::Null
    };
    let root = store.root().to_owned();
    tokio::task::spawn_blocking(move || Targets::save(&root, change, &read, unix_now()))
        .await.map_err(|_| unavailable())?
        .map_err(|_| unavailable())?
        .map_err(|reason| (StatusCode::BAD_REQUEST, Json(json!({"error":reason}))))?;
    Ok(Json(json!({"ok":true})))
}

/// Every lesson with the items that were given it and those that were not.
async fn lessons(State(store): State<Store>) -> Answer {
    let store = store.ok_or_else(unavailable)?;
    let compared = herder::application::coordination::lessons::comparison(&store)
        .map_err(|_| unavailable())?;
    Ok(Json(json!({ "lessons": compared })))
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
    let (models, problem) =
        herder::adapters::worker_accounts::save(&store.ok_or_else(unavailable)?, models)
            .map_err(|_| unavailable())?;
    Ok(Json(json!({"models": models, "problem": problem})))
}
