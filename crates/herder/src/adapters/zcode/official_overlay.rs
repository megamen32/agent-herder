//! Pure overlay of a proven official running snapshot onto observed ZCode rows,
//! plus the caller's cwd scope and recency order. No I/O and no clock reads.
use super::official_running::{Entry, Parent, Running, normalize};
use crate::adapters::ahap_contract::{AgentSession, AgentStatus};
use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::BTreeMap;

type Meta = BTreeMap<String, Value>;

#[cfg(test)]
mod tests;

const EVIDENCE: &str = "zcode-official-supervisor-running-tasks";
const DELIVERY_ROUTE: &str = "official-server-ws";

/// Without a proven snapshot the rows pass through unchanged (fail open).
pub fn merge(
    rows: Vec<AgentSession>,
    running: Option<&Running>,
    host_id: &str,
    now_ms: i64,
) -> Vec<AgentSession> {
    let Some(snapshot) = running else {
        return rows;
    };
    snapshot.entries.iter().fold(rows, |acc, entry| {
        let old = acc
            .iter()
            .find(|row| row.id == entry.task.session_id)
            .cloned();
        match observed(old, entry, snapshot, host_id, now_ms) {
            Some(row) => upsert(acc, row),
            None => acc,
        }
    })
}

fn upsert(mut rows: Vec<AgentSession>, row: AgentSession) -> Vec<AgentSession> {
    match rows.iter().position(|old| old.id == row.id) {
        Some(index) => rows[index] = row,
        None => rows.push(row),
    }
    rows
}

fn observed(
    old: Option<AgentSession>,
    entry: &Entry,
    snapshot: &Running,
    host_id: &str,
    now_ms: i64,
) -> Option<AgentSession> {
    let id = entry.task.session_id.as_str();
    let cwd = normalize(&entry.task.workspace_path)
        .to_string_lossy()
        .into_owned();
    let observed_at = rfc3339(snapshot.observed_at_ms)?;
    let expires_at = rfc3339(snapshot.expires_at_ms)?;
    let mut row = match old {
        Some(row) => row,
        None => serde_json::from_value(json!({
            "id": id,
            "harness": "zcode",
            "status": "running",
            "title": id,
            "cwd": cwd,
            "hostId": host_id,
            "lastActivity": observed_at,
            "needsPermission": false,
        }))
        .ok()?,
    };
    let mut meta = row.meta.take().unwrap_or_default();
    apply_identity(&mut meta, entry);
    meta.extend(evidence(
        entry,
        snapshot,
        [&observed_at, &expires_at],
        now_ms,
    ));
    row.harness = "zcode".into();
    row.cwd = cwd;
    row.host_id = host_id.into();
    row.status = AgentStatus::Running;
    row.needs_permission = false;
    row.last_activity = observed_at;
    row.meta = Some(meta);
    Some(row)
}

/// The observed identity replaces stale values; an absent identity is removed.
fn apply_identity(meta: &mut Meta, entry: &Entry) {
    match &entry.task.workspace_identity {
        Some(identity) => meta.insert("workspaceIdentity".into(), json!(identity)),
        None => meta.remove("workspaceIdentity"),
    };
    match &entry.parent {
        Parent::Known(Some(parent)) => meta.insert("parentSessionId".into(), json!(parent)),
        _ => meta.remove("parentSessionId"),
    };
}

fn evidence(
    entry: &Entry,
    snapshot: &Running,
    [observed_at, expires_at]: [&str; 2],
    now_ms: i64,
) -> Meta {
    let known = matches!(entry.parent, Parent::Known(_));
    [
        ("activityEvidence", json!(EVIDENCE)),
        ("activityObservedAt", json!(observed_at)),
        ("activityExpiresAt", json!(expires_at)),
        ("nativeRuntimePid", json!(snapshot.proof.pid)),
        ("nativeRuntimeGeneration", json!(snapshot.proof.generation)),
        ("nativeParentKnown", json!(known)),
        (
            "nativeActivityFresh",
            json!(snapshot.expires_at_ms > now_ms),
        ),
        ("nativeExecutor", json!("official-server")),
        ("deliveryRoute", json!(DELIVERY_ROUTE)),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

fn rfc3339(ms: i64) -> Option<String> {
    DateTime::from_timestamp_millis(ms).map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// Caller scope and recency order: the cwd filter compares normalized paths,
/// rows sort newest first by `lastActivity` (stable for equal times), and the
/// limit keeps the first rows of that order. A zero limit means unlimited.
pub fn scope(
    mut rows: Vec<AgentSession>,
    cwd: Option<&str>,
    limit: Option<usize>,
) -> Vec<AgentSession> {
    if let Some(cwd) = cwd {
        let wanted = normalize(cwd);
        rows.retain(|row| normalize(&row.cwd) == wanted);
    }
    rows.sort_by_key(|row| Reverse(activity_ms(&row.last_activity)));
    if let Some(limit) = limit.filter(|n| *n > 0) {
        rows.truncate(limit);
    }
    rows
}

fn activity_ms(at: &str) -> i64 {
    DateTime::parse_from_rfc3339(at)
        .map(|parsed| parsed.timestamp_millis())
        .unwrap_or(i64::MIN)
}
