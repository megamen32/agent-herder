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
        limit_board, limit_reset_board::ResetBoard,
        quota_targets::{Change, Targets},
        worker_limits,
        worker_models::{coding_rating, file, strength, WorkerModels},
    },
    limit_history, limit_resets::held,
};
use herder::mcp::catalog::{self, DispatchError, Dispatched};
use herder_http::primary::Primary;
use rmcp::model::CallToolResult;
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

type Store = Option<ChannelStore>;
type Answer = Result<Json<Value>, (StatusCode, Json<Value>)>;

#[derive(Clone)]
pub(super) struct ItemCosts {
    server: Primary,
    cached: Arc<Mutex<Option<(Instant, Value)>>>,
}

const ITEM_COST_TTL: Duration = Duration::from_secs(180);

fn cached_costs(cached: Option<&(Instant, Value)>, now: Instant) -> Option<&Value> {
    cached
        .filter(|(at, _)| now.duration_since(*at) < ITEM_COST_TTL)
        .map(|(_, costs)| costs)
}

fn item_cost_request() -> Result<Dispatched, DispatchError> {
    // With no topic, goal_list defaults to the brief tree before checking results.
    catalog::dispatch("goal_list", json!({"results": true, "brief": false}))
}

fn extract_item_costs(reply: Option<CallToolResult>) -> Value {
    reply
        .filter(|reply| reply.is_error != Some(true))
        .and_then(|reply| reply.structured_content)
        .and_then(|mut value| value.pointer_mut("/results/finishedMediumUsd").map(Value::take))
        .filter(Value::is_object)
        .unwrap_or(Value::Null)
}

#[cfg(test)]
#[path = "worker_model_cost_tests.rs"]
mod cost_tests;

impl ItemCosts {
    async fn read(&self) -> Value {
        // Pricing old runs is optional and may be slow. Refresh once, giving the
        // board a small time budget; if it expires the result is cached for the next read.
        let Ok(mut cached) = self.cached.clone().try_lock_owned() else {
            return Value::Null;
        };
        if let Some(costs) = cached_costs(cached.as_ref(), Instant::now()) {
            return costs.clone();
        }
        let Ok(request) = item_cost_request() else {
            return Value::Null;
        };
        let server = self.server.clone();
        let refresh = tokio::spawn(async move {
            let costs = extract_item_costs(server.panel_call(request).await);
            *cached = Some((Instant::now(), costs.clone()));
            costs
        });
        tokio::time::timeout(Duration::from_millis(300), refresh).await
            .ok().and_then(Result::ok).unwrap_or(Value::Null)
    }
}

pub(super) fn routes(store: Store, server: Primary, sso: Option<Arc<crate::oauth::OAuthService>>) -> Router {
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
    let costs = ItemCosts { server, cached: Arc::new(Mutex::new(None)) };
    let resets = super::limit_reset::routes(store.clone(), costs.clone(), sso);
    Router::new()
        .route("/api/settings/worker-models", get(read).put(write))
        .route("/api/settings/worker-models/limits", get(limits))
        .route("/api/settings/worker-models/subscriptions", get(move |State(store): State<Store>| {
            subscriptions(store, costs.clone())
        }))
        .route("/api/settings/worker-models/lessons", get(lessons))
        .route("/api/settings/worker-models/quota-target", put(write_target))
        .with_state(store)
        .merge(resets)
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
    let (strength, coding) = tokio::task::spawn_blocking(move || {
        (strength::read(&root, &draft), Some(coding_rating::read(&root, &draft)))
    }).await.unwrap_or_default();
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
        json!({"limits":limits,"strength":strength,"codingRating":coding,"checkedAt":snapshot["checkedAt"]}),
    ))
}

/// Every subscription with one bar per window for the page «Лимиты». Plans
/// are read at most every 3 minutes: the cached snapshot serves in between.
async fn subscriptions(store: Store, costs: ItemCosts) -> Answer {
    let store = store.ok_or_else(unavailable)?;
    let (models, _) = file::read(&store);
    let snapshot = worker_limits::snapshot(store.root(), &models).await;
    Ok(Json(subscription_board(store, costs, models, snapshot).await))
}

pub(super) async fn subscription_board(store: ChannelStore, costs: ItemCosts, models: WorkerModels, mut snapshot: Value) -> Value {
    let medium_costs = if snapshot["modelRates"].as_array().is_some_and(|rates| !rates.is_empty()) {
        costs.read().await
    } else {
        Value::Null
    };
    let state = store.root().parent().unwrap_or(store.root()).to_owned();
    let root = store.root().to_owned();
    let (names, own, targets, (journal, settings)) = tokio::task::spawn_blocking(move || {
        let targets = Targets::read(&root).map_err(|error| eprintln!("weekly targets unavailable: {error}")).ok();
        (limit_history::account_names(&state), account_names::load(&state), targets, held::read())
    })
        .await
        .unwrap_or_default();
    let now = unix_now();
    held::attach(&mut snapshot["plans"], journal.as_ref(), &settings, now);
    let weekly = limit_board::WeeklyBoard {
        estimates: limit_board::WeeklyEstimates {
            rates: &snapshot["modelRates"],
            read: &snapshot["readWeekly"],
            medium_costs: &medium_costs,
        },
        targets: targets.as_ref().map(|settings| (settings, &snapshot["quotaWeeks"])),
        resets: Some(ResetBoard { journal: journal.as_ref(), settings: &settings }),
    };
    let mut board = limit_board::board_with_targets(&snapshot["plans"], &snapshot["limits"],
        &models.account_plans, &names, &own, now, weekly);
    board["checkedAt"] = snapshot["checkedAt"].clone();
    board["modelRates"] = limit_board::named_rates(snapshot["modelRates"].clone(), &board["subscriptions"]);
    board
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
