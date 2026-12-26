//! `/api/autopilot/*`: the autopilot switches the web UI reads on every page load.
//! The durable state is the files the Rust judge already reads (`autopilot-policy.json`,
//! `sessions.json`, `choices.json` in the autopilot state directory). The decisions are
//! in the pure sibling modules; these handlers read, decide, write and respond.
//! Goal control and choice resume have no Rust backend yet and answer as unavailable.
mod choices;
mod choice_status;
#[cfg(test)]
mod choice_status_http_tests;
mod policy;
mod sessions;
mod store;

use super::*;
use axum::routing::{get, post};
use std::{
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

type Reply = Result<Json<Value>, Error>;

pub(super) fn routes() -> Router<Panel> {
    Router::new()
        .route("/api/autopilot/overview", get(overview))
        .route("/api/autopilot/choices", get(choices))
        // Compatibility: legacy choices may still hold sessions; no selector
        // may clear them through this obsolete, unported mutation.
        .route("/api/autopilot/choices/select", post(select_choice))
        .route("/api/autopilot/sessions/{harness}/{id}/choice-status", get(choice_status::get))
        .route("/api/autopilot/policy", get(get_policy).put(put_policy))
        .route("/api/autopilot/goals/{harness}/{id}", get(goal).put(put_goal))
        .route(
            "/api/autopilot/sessions/{harness}/{id}",
            get(session).put(put_session).delete(delete_session),
        )
}

/// Serializes the read-check-write of the durable files within this process.
static WRITES: Mutex<()> = Mutex::new(());

fn exclusive<T>(write: impl FnOnce() -> T) -> T {
    let guard = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let out = write();
    drop(guard);
    out
}

fn bad(message: &str) -> Error {
    (StatusCode::BAD_REQUEST, Json(json!({"error": message})))
}

fn unavailable() -> Error {
    error(StatusCode::SERVICE_UNAVAILABLE, "autopilot_store_unavailable")
}

/// The current time as an RFC 3339 string and in epoch milliseconds.
fn now() -> (String, i64) {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let at = chrono::DateTime::<chrono::Utc>::from_timestamp(elapsed.as_secs() as i64, elapsed.subsec_nanos())
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_owned());
    (at, elapsed.as_millis() as i64)
}

fn effective() -> policy::Effective {
    let legacy = policy::legacy_from_env(
        std::env::var("AGENT_HERDER_AUTOPILOT_ALL_SESSIONS").ok().as_deref(),
        std::env::var("AGENT_HERDER_AUTOPILOT_SESSION_ID").ok().as_deref(),
    );
    policy::resolve(store::load_policy(&store::policy_path()), legacy)
}

fn sessions_file() -> Result<Value, Error> {
    store::load(&store::sessions_path(), sessions::empty_file(), sessions::valid_file).map_err(|()| unavailable())
}

async fn overview() -> Reply {
    Ok(Json(sessions::overview(&effective(), &sessions_file()?)))
}

#[derive(Deserialize)]
struct ChoiceQuery {
    status: Option<String>,
}

async fn choices(Query(query): Query<ChoiceQuery>) -> Reply {
    if query.status.as_deref().is_some_and(|status| status != "pending") {
        return Err(bad("status must be pending"));
    }
    let empty = choices::empty_file();
    let file = store::load(&store::choices_path(), empty, choices::valid_file).map_err(|()| unavailable())?;
    Ok(Json(choices::view(&file, now().1)))
}

async fn select_choice(Json(body): Json<Value>) -> Reply {
    choices::select_request(&body).map_err(bad)?;
    // Resuming the agent on the selected goal has no Rust backend yet.
    Err(error(StatusCode::SERVICE_UNAVAILABLE, "autopilot_choice_resume_unavailable"))
}

async fn get_policy() -> Reply {
    Ok(Json(policy::state_view(&effective())))
}

async fn put_policy(Json(body): Json<Value>) -> Reply {
    let (at, _) = now();
    let revision = format!("r1-{}", uuid::Uuid::new_v4());
    let path = store::policy_path();
    exclusive(|| -> Reply {
        let loaded = store::load_policy(&path);
        match policy::decide_put(&body, &loaded, &at, &revision) {
            policy::Put::Invalid(message) => Err(bad(&message)),
            policy::Put::Conflict => Err((
                StatusCode::CONFLICT,
                Json(json!({"error": "409 policy_revision_conflict", "current": policy::state_view(&effective())})),
            )),
            policy::Put::Write(document) => {
                store::write_json(&path, &document).map_err(|_| unavailable())?;
                Ok(Json(policy::state_view(&effective())))
            }
        }
    })
}

async fn goal() -> Reply {
    Ok(Json(json!({"available": false, "goal": null, "reason": "goal_control_not_ported"})))
}

async fn put_goal() -> Reply {
    Err((
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({"available": false, "error": "goal_control_not_ported"})),
    ))
}

#[derive(Deserialize)]
struct CwdQuery {
    cwd: Option<String>,
}

fn target_or_bad(harness: &str, id: &str) -> Result<(), Error> {
    if sessions::is_target(harness, id) {
        Ok(())
    } else {
        Err(bad("unsupported harness or empty session id"))
    }
}

async fn session(Path((harness, id)): Path<(String, String)>, Query(query): Query<CwdQuery>) -> Reply {
    target_or_bad(&harness, &id)?;
    let file = sessions_file()?;
    let row = sessions::find(&file, &harness, &id);
    let cwd = sessions::effective_cwd(query.cwd, row);
    Ok(Json(sessions::view(&harness, &id, row, &effective(), &cwd)))
}

async fn put_session(Path((harness, id)): Path<(String, String)>, Json(body): Json<Value>) -> Reply {
    target_or_bad(&harness, &id)?;
    let (enabled, cwd) = sessions::parse_put(&body).map_err(bad)?;
    let (at, _) = now();
    let path = store::sessions_path();
    exclusive(|| -> Reply {
        let file = store::load(&path, sessions::empty_file(), sessions::valid_file).map_err(|()| unavailable())?;
        let next = sessions::put(&file, &harness, &id, &cwd, enabled, &at);
        store::write_json(&path, &next).map_err(|_| unavailable())?;
        let row = sessions::find(&next, &harness, &id);
        Ok(Json(sessions::view(&harness, &id, row, &effective(), &cwd)))
    })
}

async fn delete_session(Path((harness, id)): Path<(String, String)>, Query(query): Query<CwdQuery>) -> Reply {
    target_or_bad(&harness, &id)?;
    let path = store::sessions_path();
    exclusive(|| -> Reply {
        let file = store::load(&path, sessions::empty_file(), sessions::valid_file).map_err(|()| unavailable())?;
        let next = sessions::reset(&file, &harness, &id);
        store::write_json(&path, &next).map_err(|_| unavailable())?;
        let row = sessions::find(&next, &harness, &id);
        let cwd = sessions::effective_cwd(query.cwd, row);
        Ok(Json(sessions::view(&harness, &id, row, &effective(), &cwd)))
    })
}
