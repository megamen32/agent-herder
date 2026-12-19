//! Pure decision over the official ZCode supervisor's read-only control answers.
//! The edge sends `status` and `running-tasks`; this module decides which tasks
//! are proven running for one runtime generation. It performs no I/O.
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

#[cfg(test)]
mod tests;

/// Same lifetime the TS supervisor reader grants a running snapshot.
pub const EXPIRY_MS: i64 = 15_000;
const MAX_SAFE: i64 = (1 << 53) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    Transport,
    Rejected,
    NotReady,
    InvalidTasks,
    GenerationChanged,
}

/// The runtime generation a snapshot is bound to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proof {
    pub pid: i64,
    pub generation: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub session_id: String,
    pub workspace_path: String,
    pub workspace_identity: Option<String>,
}

/// One row of the native session table, read only to resolve lineage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lineage {
    pub session_id: String,
    pub parent_id: Option<String>,
    pub directory: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parent {
    Unknown,
    Known(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub task: Task,
    pub parent: Parent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub observed_at_ms: i64,
    pub expires_at_ms: i64,
    pub proof: Proof,
    pub entries: Vec<Entry>,
}

/// The result of an `ok` reply that echoes the request id.
pub fn reply(value: &Value, id: &str) -> Result<Value, Unavailable> {
    if value["id"].as_str() != Some(id) || value["ok"] != true {
        return Err(Unavailable::Rejected);
    }
    Ok(value["result"].clone())
}

/// A `status` answer that proves a ready runtime with a valid pid and generation.
pub fn ready(status: &Value) -> Result<Proof, Unavailable> {
    let pid = safe(&status["pid"]);
    let generation = safe(&status["generation"]);
    match (status["state"].as_str(), pid, generation) {
        (Some("ready"), Some(pid), Some(generation)) if pid > 0 => Ok(Proof { pid, generation }),
        _ => Err(Unavailable::NotReady),
    }
}

/// A safe integer, checked as a range so `i64::MIN` is rejected without `abs()`.
fn safe(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .filter(|n| (-MAX_SAFE..=MAX_SAFE).contains(n))
}

/// Validates a `running-tasks` answer. Any malformed row rejects the whole answer.
pub fn tasks(value: &Value) -> Result<Vec<Task>, Unavailable> {
    value
        .as_array()
        .ok_or(Unavailable::InvalidTasks)?
        .iter()
        .map(task)
        .collect()
}

fn task(value: &Value) -> Result<Task, Unavailable> {
    let session_id = value["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Unavailable::InvalidTasks)?;
    let workspace_path = value["workspacePath"]
        .as_str()
        .filter(|p| p.starts_with('/'))
        .ok_or(Unavailable::InvalidTasks)?;
    let workspace_identity = match value.get("workspaceIdentity") {
        None => None,
        Some(Value::String(identity)) => Some(identity.clone()),
        Some(_) => return Err(Unavailable::InvalidTasks),
    };
    Ok(Task {
        session_id: session_id.into(),
        workspace_path: workspace_path.into(),
        workspace_identity,
    })
}

/// Lexical resolve: drops `.` and folds `..`, like the TS `resolve` used for workspaces.
pub fn normalize(path: &str) -> PathBuf {
    Path::new(path)
        .components()
        .fold(PathBuf::new(), |mut acc, part| {
            match part {
                Component::ParentDir => {
                    acc.pop();
                }
                Component::CurDir => {}
                other => acc.push(other),
            }
            acc
        })
}

/// Lineage is trusted only when the native directory is the task's workspace.
/// Missing or mismatched lineage is `Unknown`; it never removes the running proof.
pub fn entries(tasks: Vec<Task>, lineage: &[Lineage]) -> Vec<Entry> {
    tasks
        .into_iter()
        .map(|task| {
            let parent = match lineage.iter().find(|row| row.session_id == task.session_id) {
                Some(Lineage {
                    parent_id,
                    directory: Some(directory),
                    ..
                }) if normalize(directory) == normalize(&task.workspace_path) => {
                    Parent::Known(parent_id.clone().filter(|id| !id.is_empty()))
                }
                _ => Parent::Unknown,
            };
            Entry { task, parent }
        })
        .collect()
}

/// Decides the running snapshot: the runtime must be the same generation after
/// the task list was read, otherwise nothing is proven.
pub fn decide(
    proof: Proof,
    tasks: Vec<Task>,
    after: &Value,
    lineage: &[Lineage],
    observed_at_ms: i64,
) -> Result<Running, Unavailable> {
    if ready(after).ok() != Some(proof) {
        return Err(Unavailable::GenerationChanged);
    }
    Ok(Running {
        observed_at_ms,
        expires_at_ms: observed_at_ms + EXPIRY_MS,
        proof,
        entries: entries(tasks, lineage),
    })
}
