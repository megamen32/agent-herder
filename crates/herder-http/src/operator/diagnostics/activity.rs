//! The page "Статистика": the last counted report at once, a new one counted behind it.
use super::configured_path;
use axum::{
    Json, Router,
    extract::{Query, State},
    routing::get,
};
use herder::application::activity_statistics::{Places, Progress, Report, empty, refresh, snapshot};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

#[cfg(test)]
#[path = "activity_tests.rs"]
mod tests;

const FRESH_MS: i64 = 60 * 60_000;
/// A failed count is tried again by itself after this.
const RETRY_MS: i64 = 10 * 60_000;

#[derive(Clone)]
struct Statistics {
    places: Arc<Places>,
    run: Arc<Mutex<Run>>,
}

/// One count at a time: a pass counts all periods.
#[derive(Clone, Default)]
struct Run {
    running: bool,
    progress: Option<Progress>,
    /// When the last count failed and why.
    failed: Option<(i64, String)>,
}

#[derive(Deserialize)]
struct Window {
    days: Option<f64>,
    refresh: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Answer {
    #[serde(flatten)]
    report: Report,
    refreshing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<Progress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh_error: Option<String>,
}

/// Pure: whether this request starts a count.
fn starts(run: &Run, asked: bool, counted_ms: Option<i64>, now_ms: i64) -> bool {
    let stale = counted_ms.is_none_or(|at| now_ms - at >= FRESH_MS);
    let rested = run.failed.as_ref().is_none_or(|(at, _)| now_ms - at >= RETRY_MS);
    !run.running && (asked || (stale && rested))
}

fn lock(run: &Mutex<Run>) -> MutexGuard<'_, Run> {
    run.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> i64 {
    chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp_millis()
}

async fn stats(State(own): State<Statistics>, Query(window): Query<Window>) -> Json<Answer> {
    let days = window.days.filter(|days| days.is_finite()).unwrap_or(30.).round().clamp(1., 365.) as u32;
    let places = own.places.clone();
    let counted = tokio::task::spawn_blocking(move || snapshot(&places.cache, days)).await.ok().flatten();
    let counted_ms = counted
        .as_ref()
        .and_then(|report| chrono::DateTime::parse_from_rfc3339(&report.generated_at).ok())
        .map(|at| at.timestamp_millis());
    let now_ms = now_ms();
    let run = {
        let mut run = lock(&own.run);
        if starts(&run, window.refresh.as_deref() == Some("1"), counted_ms, now_ms) {
            *run = Run { running: true, ..Run::default() };
            tokio::spawn(count(own.clone(), days, now_ms));
        }
        run.clone()
    };
    Json(Answer {
        report: counted.unwrap_or_else(|| empty(days, now_ms)),
        refreshing: run.running,
        progress: run.progress,
        refresh_error: run.failed.map(|(_, why)| why),
    })
}

async fn count(own: Statistics, days: u32, now: i64) {
    let (places, run) = (own.places.clone(), own.run.clone());
    let done = tokio::task::spawn_blocking(move || refresh(&places, days, now, &|progress| lock(&run).progress = Some(progress))).await;
    let failed = match done {
        Ok(Ok(())) => None,
        Ok(Err(why)) => Some(why.to_string()),
        Err(_) => Some("расчёт прервался".to_owned()),
    };
    *lock(&own.run) = Run { failed: failed.map(|why| (now_ms(), why)), ..Run::default() };
}

pub(super) fn router(home: PathBuf) -> Router {
    let places = Places {
        codex: configured_path(&home, "CODEX_HOME", ".codex"),
        opencode: configured_path(&home, "OPENCODE_DB_PATH", ".local/share/opencode/opencode.db"),
        zcode: configured_path(&home, "ZCODE_DB_PATH", ".zcode/cli/db/db.sqlite"),
        cache: home.join(".cache/agent-herder"),
    };
    Router::new()
        .route("/api/statistics/activity", get(stats))
        .with_state(Statistics { places: Arc::new(places), run: Arc::default() })
}
