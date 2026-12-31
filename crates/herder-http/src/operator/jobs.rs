//! Owner-backed jobs with a read-only compatibility path for TS history.
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use herder::application::scoped_stop::migration_quarantine::digest;
use herder_http::primary::Primary;
use herder::{
    application::automation_jobs::JobRecord,
    mcp::catalog,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, fs, io, path::PathBuf};

type Failure = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, Failure>;

#[derive(Clone)]
struct Registry {
    server: Primary,
    path: PathBuf,
    host: String,
}

#[derive(Deserialize)]
struct Snapshot {
    version: u32,
    jobs: Vec<Value>,
}

fn unavailable(message: &str) -> Failure {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"available":false,"error":message})),
    )
}

async fn records(registry: Registry) -> Result<Vec<Value>, Failure> {
    tokio::task::spawn_blocking(move || {
        let raw = match fs::read(registry.path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(_) => return Err(unavailable("Job registry is unreadable")),
        };
        let snapshot: Snapshot =
            serde_json::from_slice(&raw).map_err(|_| unavailable("Invalid job history"))?;
        if snapshot.version != 1 {
            return Err(unavailable("Invalid job history"));
        }
        let mut rows = Vec::new();
        for mut row in snapshot.jobs {
            if row["durableOnce"] == true || row["kind"] == "native-stock-case" {
                let valid = row["onceKey"]
                    .as_str()
                    .filter(|k| !k.is_empty())
                    .is_some_and(|key| row["id"] == format!("job_{}", digest(key.as_bytes())));
                if !valid
                    || row["durableOnce"] != true
                    || !matches!(
                        row["state"].as_str(),
                        Some(
                            "queued"
                                | "running"
                                | "waiting"
                                | "cancelling"
                                | "completed"
                                | "failed"
                                | "cancelled"
                                | "interrupted"
                        )
                    )
                {
                    return Err(unavailable("Invalid durable job history"));
                }
            }
            if !["id", "kind", "state"].iter().all(|k| row[*k].is_string()) {
                continue;
            }
            // Explicit HerderJob public fields. Private retained input and response
            // history are stored alongside these in the same JSON object.
            row.as_object_mut().unwrap().retain(|key, _| {
                matches!(
                    key.as_str(),
                    "id" | "kind"
                        | "state"
                        | "createdAt"
                        | "updatedAt"
                        | "ownerSessionId"
                        | "progress"
                        | "statusMessage"
                        | "result"
                        | "error"
                        | "resultRef"
                        | "requestFingerprint"
                        | "durableOnce"
                        | "onceKey"
                )
            });
            if let Some(result) = row.get_mut("result") {
                strip_private(result);
            }
            rows.push(row);
        }
        Ok(rows)
    })
    .await
    .map_err(|_| unavailable("Job registry is unreadable"))?
}
fn strip_private(value: &mut Value) {
    match value {
        Value::Object(fields) => fields.retain(|key, child| {
            if matches!(
                key.as_str(),
                "zcodeInput"
                    | "deliveryResponseBaseline"
                    | "deliveryResponseReceipt"
                    | "transcript"
            ) {
                return false;
            }
            strip_private(child);
            true
        }),
        Value::Array(items) => items.iter_mut().for_each(strip_private),
        _ => (),
    }
}

// Only an absent capability permits fallback. A rejected call is authoritative.
async fn owner(registry: &Registry, tool: &str, args: Value) -> Result<Option<Value>, Failure> {
    let request = match catalog::dispatch(tool, args) {
        Ok(request) => request,
        Err(catalog::DispatchError::UnknownTool) => return Ok(None),
        Err(_) => return Err(unavailable("Invalid scoped job request")),
    };
    let Some(result) = registry.server.panel_call(request).await else {
        return Ok(None);
    };
    if result.is_error == Some(true) {
        if result
            .structured_content
            .as_ref()
            .is_some_and(|v| v["code"] == "unauthorized")
        {
            return Err((StatusCode::FORBIDDEN, Json(json!({"error":"unauthorized"}))));
        }
        return Err(unavailable("Scoped job owner unavailable"));
    }
    result
        .structured_content
        .map(Some)
        .ok_or_else(|| unavailable("Invalid scoped job response"))
}

fn native_job(value: Value) -> Result<Value, Failure> {
    let record: JobRecord =
        serde_json::from_value(value).map_err(|_| unavailable("Invalid scoped job record"))?;
    let timestamp = |ms: u64| {
        i64::try_from(ms)
            .ok()
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            .ok_or_else(|| unavailable("Invalid job timestamp"))
    };
    let mut job = json!({"id":record.id,"kind":record.kind,"state":record.state,
        "createdAt":timestamp(record.created_at_ms)?,"updatedAt":timestamp(record.updated_at_ms)?,
        "resultRef":format!("herder://jobs/{}",record.id),"progress":f64::from(record.progress)/100.});
    for (key, value) in [
        ("ownerSessionId", record.owner_session_id),
        ("statusMessage", record.status_message),
        ("error", record.error),
    ] {
        if let Some(s) = value {
            job[key] = json!(s);
        }
    }
    if let Some(mut result) = record.result {
        strip_private(&mut result);
        job["result"] = result;
    }
    Ok(job)
}
fn owner_record(mut response: Value, id: &str) -> Result<Option<Value>, Failure> {
    let value = response
        .get_mut("job")
        .ok_or_else(|| unavailable("Invalid scoped job response"))?
        .take();
    if value.is_null() {
        return Ok(None);
    }
    if value["id"] != id {
        return Err(unavailable("Scoped job identity mismatch"));
    }
    native_job(value).map(Some)
}
fn missing() -> Failure {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error":"Job not found"})),
    )
}

type Params = HashMap<String, String>;
async fn list(State(registry): State<Registry>, Query(params): Query<Params>) -> Reply {
    let limit = params
        .get("limit")
        .filter(|s| !s.is_empty())
        .and_then(|s| {
            let s = s.trim();
            if s.is_empty() {
                Some(0.)
            } else {
                s.parse::<f64>().ok()
            }
        })
        .filter(|n| n.is_finite())
        .unwrap_or(100.)
        .clamp(1., 500.) as usize;
    let mut jobs = match owner(&registry, "workflow_runs", json!({"jobs":true,"full":true,"limit":limit})).await? {
        Some(mut response) => {
            let rows = response["jobs"]
                .as_array_mut()
                .ok_or_else(|| unavailable("Invalid scoped job list"))?;
            rows.drain(..)
                .map(native_job)
                .collect::<Result<Vec<_>, _>>()?
        }
        None => records(registry).await?,
    };
    jobs.sort_by(|a, b| b["createdAt"].as_str().cmp(&a["createdAt"].as_str()));
    jobs.truncate(limit);
    Ok(Json(json!({"jobs":jobs})))
}

async fn detail(
    State(registry): State<Registry>,
    Path(id): Path<String>,
    Query(params): Query<Params>,
) -> Reply {
    let param = |k: &str| params.get(k).map(String::as_str).unwrap_or("").trim();
    let host = param("hostId");
    let session = param("sessionId");
    let harness = param("harness");
    let queue_kind = format!("Возобновление очереди ({harness})");
    if !host.is_empty() {
        let input = param("inputId");
        if !herder::adapters::profiles::profile(harness).jobs || session.is_empty() || input.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(
                    json!({"error":"Remote queue job reads require exact host, harness, session and inputId."}),
                ),
            ));
        }
        if [host, session, input]
            .iter()
            .any(|s| s.encode_utf16().count() > 512)
            || session.chars().any(|c| c.is_ascii_control())
            || host
                .chars()
                .any(|c| c.is_whitespace() || c.is_ascii_control() || matches!(c, '/' | '\\'))
        {
            return Err(unavailable(
                "Точный host, session, inputId и jobId обязательны.",
            ));
        }
        let key = format!(
            "session-queue-resume\0{}",
            json!([host, harness, session, input])
        );
        if id != format!("job_{}", digest(key.as_bytes())) {
            return Err(unavailable(
                "Job не соответствует точному действию и сессии.",
            ));
        }
        if !registry.host.eq_ignore_ascii_case(host) {
            return Err(unavailable("Владелец durable job недоступен."));
        }
    }
    if let Some(response) = owner(&registry, "workflow_status", json!({"job_id":id})).await? {
        if let Some(job) = owner_record(response, &id)? {
            if !host.is_empty()
                && (job["ownerSessionId"] != session
                    || job["kind"] != queue_kind.as_str())
            {
                return Err(missing());
            }
            return Ok(Json(json!({"job":job})));
        }
        if !id.starts_with("job_") {
            return Err(missing());
        }
    }
    let job = records(registry)
        .await?
        .into_iter()
        .rev()
        .find(|j| j["id"] == id)
        .filter(|j| {
            host.is_empty()
                || (j["ownerSessionId"] == session && j["kind"] == queue_kind.as_str())
        })
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error":"Job not found"})),
            )
        })?;
    Ok(Json(json!({"job":job})))
}
async fn cancel(
    State(registry): State<Registry>,
    Path(id): Path<String>,
    Query(params): Query<Params>,
) -> Reply {
    if ["hostId", "harness", "sessionId", "inputId"]
        .iter()
        .any(|key| params.contains_key(*key))
    {
        return Err(unavailable("Scoped queue cancellation is unavailable"));
    }
    let response = owner(&registry, "workflow_cancel", json!({"job_id":id}))
        .await?
        .ok_or_else(|| unavailable("Active job cancellation owner unavailable"))?;
    let job = owner_record(response, &id)?.ok_or_else(|| {
        if id.starts_with("job_") {
            unavailable("Legacy job cancellation owner unavailable")
        } else {
            missing()
        }
    })?;
    Ok(Json(json!({"job":job})))
}

pub(super) fn routes(home: PathBuf, host: String, server: Primary) -> Router {
    let path = std::env::var_os("AGENT_HERDER_JOBS_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state/agent-herder/jobs.json"));
    Router::new()
        .route("/api/jobs", get(list))
        .route("/api/jobs/{id}", get(detail))
        .route("/api/jobs/{id}/cancel", post(cancel))
        .with_state(Registry { path, host, server })
}
