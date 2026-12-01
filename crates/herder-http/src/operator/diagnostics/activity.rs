use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    time::SystemTime,
};
type Error = (StatusCode, Json<Value>);
fn failed(code: &str) -> Error {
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
#[derive(Deserialize)]
pub(super) struct LogQuery {
    lines: Option<String>,
    since: Option<String>,
}
pub(super) async fn logs(Query(q): Query<LogQuery>) -> Result<Json<Value>, Error> {
    let limit = q
        .lines
        .as_deref()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(400)
        .min(2000);
    let since = q.since.filter(|s| {
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" :.-".contains(&c))
    });
    let date = since.clone();
    let lines = tokio::task::spawn_blocking(move || {
        // Free-form MESSAGE can contain arbitrary credentials. Request only
        // numeric journald metadata, even before the output is parsed.
        let mut cmd = Command::new("/usr/bin/timeout");
        cmd.args([
            "-k",
            "1",
            "8",
            "/usr/bin/journalctl",
            "--user-unit=agent-herder.service",
            "--no-pager",
            "--quiet",
            "--output=json",
            "--output-fields=PRIORITY,_PID",
            "-n",
            &limit.to_string(),
        ]);
        if let Some(date) = date {
            cmd.arg("--since").arg(date);
        }
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .stdin(Stdio::null())
            .spawn()
            .ok()?;
        let mut bytes = Vec::new();
        let read = child.stdout.take()?.take(4_194_305).read_to_end(&mut bytes);
        if !child.wait().ok()?.success() || read.is_err() || bytes.len() > 4_194_304 {
            return None;
        }
        let mut rows = Vec::new();
        for line in bytes.split(|c| *c == b'\n').filter(|s| !s.is_empty()) {
            let e: Value = serde_json::from_slice(line).ok()?;
            let ts = e["__REALTIME_TIMESTAMP"].as_str()?.parse::<i64>().ok()?;
            let time = chrono::DateTime::from_timestamp_micros(ts)?.to_rfc3339();
            let priority = e["PRIORITY"].as_str().and_then(|s| s.parse::<u8>().ok());
            let pid = e["_PID"].as_str().and_then(|s| s.parse::<u32>().ok());
            rows.push(format!(
                "{time} agent-herder.service {} pid={} priority={}",
                if priority.is_some_and(|n| n <= 3) {
                    "error"
                } else {
                    "event"
                },
                pid.map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
                priority
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "?".into())
            ));
        }
        Some(rows)
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| failed("journal_unavailable"))?;
    let now: chrono::DateTime<chrono::Utc> = SystemTime::now().into();
    Ok(Json(
        json!({"at":now.to_rfc3339(),"unit":"agent-herder.service","lines":lines,"since":since,"truncated":lines.len()>=limit,"metadataOnly":true}),
    ))
}
