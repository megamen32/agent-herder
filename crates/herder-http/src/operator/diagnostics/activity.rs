use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs::File, io::Read, path::PathBuf};
type Error = (StatusCode, Json<Value>);
pub(super) fn failed(code: &str) -> Error {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"available":false,"error":code})),
    )
}
fn renderable(v: &Value) -> bool {
    let distribution = |s: &Value| {
        s["percentilesSec"].is_object()
            && s["coverage"].as_array().is_some_and(|rows| {
                rows.iter()
                    .all(|r| r["percent"].is_number() && r["seconds"].is_number())
            })
            && s["histogram"].as_array().is_some_and(|rows| {
                rows.iter()
                    .all(|r| r["percent"].is_number() && r["label"].is_string())
            })
    };
    let deep = &v["deep"];
    v["source"].is_object()
        && v["sample"].is_object()
        && distribution(&v["sameFileRevisits"])
        && distribution(&v["activityGaps"])
        && deep["tokens"].is_object()
        && deep["durationSec"].is_object()
        && deep["models"].as_array().is_some_and(|rows| {
            rows.iter()
                .all(|r| r["name"].is_string() && r["count"].is_number())
        })
        && deep["sessionsByDay"].as_array().is_some_and(|rows| {
            rows.iter()
                .all(|r| r["day"].is_string() && r["count"].is_number())
        })
}
#[derive(Deserialize)]
pub(super) struct Window {
    days: Option<String>,
    refresh: Option<String>,
}
pub(super) async fn stats(
    State(home): State<PathBuf>,
    Query(window): Query<Window>,
) -> Result<Json<Value>, Error> {
    let days = window
        .days
        .as_deref()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite())
        .unwrap_or(30.)
        .round()
        .clamp(1., 365.) as u32;
    let path = home.join(format!(
        ".cache/agent-herder/activity-statistics-{days}d.json"
    ));
    let mut v = tokio::task::spawn_blocking(move || {
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(4_194_305)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > 4_194_304 {
            return None;
        }
        let v: Value = serde_json::from_slice(&bytes).ok()?;
        (v["computationVersion"] == 3
            && v["schemaVersion"] == 2
            && v["windowDays"] == days
            && v["generatedAt"].is_string()
            && v["deep"].is_object()
            && v["codexDeep"].is_object()
            && renderable(&v)
            && v["byHarness"]
                .as_array()
                .is_some_and(|rows| rows.iter().all(renderable)))
        .then_some(v)
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| failed("statistics_snapshot_unavailable"))?;
    v["refreshing"] = json!(false);
    v["refreshAvailable"] = json!(false);
    if window.refresh.as_deref() == Some("1") {
        v["refreshError"] =
            json!("Обновление статистики недоступно. Показан последний сохранённый расчёт.");
    }
    Ok(Json(v))
}
