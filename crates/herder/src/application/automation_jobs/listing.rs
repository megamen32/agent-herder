//! What a listing of jobs answers. Whole jobs carry their results and
//! metadata: 100 of them once made one answer of 3.9 million characters. So a
//! listing answers short summary rows of the newest jobs by default, and whole
//! jobs only when asked (`full: true`); one job is read whole by its id.

use super::JobRecord;
use serde_json::{Value, json};

/// Rows a listing answers when the caller names no limit.
pub const DEFAULT_ROWS: usize = 20;
/// The most rows any listing answers.
pub const MAX_ROWS: usize = 500;
/// Characters kept of a status message or an error in a summary row.
const TEXT: usize = 160;

/// How many jobs a listing answers.
pub fn listed(limit: Option<u32>) -> usize {
    limit.map_or(DEFAULT_ROWS, |limit| limit as usize).min(MAX_ROWS)
}

fn clipped(text: Option<&str>) -> Value {
    match text {
        None => Value::Null,
        Some(text) if text.chars().count() <= TEXT => json!(text),
        Some(text) => json!(format!("{}…", text.chars().take(TEXT).collect::<String>())),
    }
}

/// One job in a few hundred characters: what it is, how it stands, never its result.
pub fn summary(job: &JobRecord) -> Value {
    let workflow = job.metadata.as_ref().and_then(|metadata| metadata["workflow_name"].as_str());
    json!({
        "id": job.id,
        "kind": job.kind,
        "state": job.state,
        "created_at_ms": job.created_at_ms,
        "updated_at_ms": job.updated_at_ms,
        "progress": job.progress,
        "workflow": workflow,
        "status_message": clipped(job.status_message.as_deref()),
        "error": clipped(job.error.as_deref()),
    })
}

/// The answer of a listing: summary rows, or whole jobs when `full`.
pub fn page(jobs: &[JobRecord], full: bool) -> Value {
    if full {
        return json!({"jobs": jobs});
    }
    json!({
        "jobs": jobs.iter().map(summary).collect::<Vec<_>>(),
        "rows": "summary; full: true answers whole jobs, workflow_status with job_id one job",
    })
}

#[cfg(test)]
#[path = "listing_tests.rs"]
mod tests;
