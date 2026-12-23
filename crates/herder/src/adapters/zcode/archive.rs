//! ZCode `archiveSession` for the AHAP observer, ported from TS
//! `ZcodeAdapter.archiveSession`. Decisions are pure. Effects are one read-only
//! index lookup and two native `zcode-task` calls at the edge. Success needs the
//! native archived list to name the task; an acknowledgement alone is not a
//! receipt, and any ambiguity is reported as an explicit unknown outcome.
use super::connection::{ZcodeConnection, ZcodeConnectionError, ZcodeInstance};
use crate::adapters::{ahap_dispatch::Fault, zcode::directory::names};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

#[cfg(test)]
mod tests;

const CHANNEL: &str = "zcode-task";
const IO: Duration = Duration::from_secs(5);
const MAX_ID_UTF16: usize = 4096;
const INVALID_ID: Fault = Fault {
    code: -32602,
    message: "ZCode archive requires an exact session id",
    data: None,
};

/// Workspace triple the native task service validates. Mirrors the TS
/// `sessionWorkspaces` entry: native directory first, then the index row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub cwd: String,
    pub identity: String,
    pub key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskRow {
    pub workspace_path: Option<String>,
    pub identity: Option<String>,
    pub key: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeRow {
    pub directory: Option<String>,
    pub workspace_id: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    NotAttempted {
        reason: &'static str,
        retryable: bool,
    },
    Rejected,
    Unknown(&'static str),
}

fn present(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty())
}

pub fn valid_id(id: &str) -> bool {
    !id.trim().is_empty()
        && id.encode_utf16().count() <= MAX_ID_UTF16
        && !id.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
}

pub fn validate(id: &str) -> Result<&str, Fault> {
    if valid_id(id) {
        Ok(id)
    } else {
        Err(INVALID_ID)
    }
}

pub fn resolve_target(task: &TaskRow, native: &NativeRow) -> Option<Target> {
    let cwd = present(native.directory.clone()).or_else(|| present(task.workspace_path.clone()))?;
    if !Path::new(&cwd).is_absolute() {
        return None;
    }
    let identity = present(native.workspace_id.clone())
        .or_else(|| present(task.identity.clone()))
        .unwrap_or_else(|| cwd.clone());
    let key = present(task.key.clone()).unwrap_or_else(|| cwd.clone());
    Some(Target { cwd, identity, key })
}

pub fn workspace(t: &Target) -> Value {
    json!({"workspacePath": t.cwd, "workspaceIdentity": t.identity, "workspaceKey": t.key})
}

pub fn params_for(t: &Target, id: &str) -> Value {
    let mut params = workspace(t);
    params["taskId"] = json!(id);
    params
}

/// Falsy in the TS sense: the identity check is skipped only when the native
/// acknowledgement carries no identity at all.
fn falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::String(s) => s.is_empty(),
        Value::Number(n) => n.as_f64() == Some(0.0),
        _ => false,
    }
}

fn same_task(task: &Value, id: &str, t: &Target) -> bool {
    task["taskId"] == id
        && names(&task["workspacePath"], &t.cwd)
        && (falsy(&task["workspaceIdentity"]) || task["workspaceIdentity"] == t.identity)
}

pub fn ack_confirms(ack: &Value, id: &str, t: &Target) -> bool {
    same_task(ack, id, t)
}

pub fn list_confirms(list: &Value, id: &str, t: &Target) -> bool {
    list.as_array()
        .is_some_and(|rows| rows.iter().any(|row| same_task(row, id, t)))
}

pub fn rpc_failure(err: &ZcodeConnectionError) -> Failure {
    match err {
        ZcodeConnectionError::RemoteRpcError(_) => Failure::Rejected,
        ZcodeConnectionError::ServerUnavailable => Failure::NotAttempted {
            reason: "runtime_unavailable",
            retryable: true,
        },
        _ => Failure::Unknown("native_rpc_outcome_unknown"),
    }
}

pub fn fault(failure: &Failure) -> Fault {
    let (message, data) = match failure {
        Failure::NotAttempted { reason, retryable } => (
            "ZCode archive not attempted; nothing was changed",
            json!({"method":"archiveSession","outcome":"not_attempted","retryable":retryable,"reason":reason}),
        ),
        Failure::Rejected => (
            "ZCode archive rejected by the native task service",
            json!({"method":"archiveSession","outcome":"rejected","retryable":false}),
        ),
        Failure::Unknown(reason) => (
            "ZCode archive outcome unknown; check the native archived list before retrying",
            json!({"method":"archiveSession","outcome":"unknown","retryable":false,"reason":reason}),
        ),
    };
    Fault {
        code: -32000,
        message,
        data: Some(data),
    }
}

pub fn archived(id: &str) -> Value {
    json!({"ok": true, "sessionId": id})
}

fn column(db: &Connection, table: &str, name: &'static str) -> &'static str {
    let found = db
        .prepare(&format!("select * from {table} limit 0"))
        .is_ok_and(|stmt| stmt.column_names().contains(&name));
    if found { name } else { "null" }
}

fn read_rows(
    tasks: &Connection,
    native: Option<&Connection>,
    id: &str,
) -> rusqlite::Result<Option<(TaskRow, NativeRow)>> {
    let identity = column(tasks, "tasks", "workspace_identity");
    let key = column(tasks, "tasks", "workspace_key");
    let task = tasks
        .query_row(
            &format!(
                "select workspace_path, {identity}, {key} from tasks
                 where task_id=?1 and coalesce(deleted,0)=0
                 order by updated_at desc, rowid desc limit 1"
            ),
            [id],
            |r| {
                Ok(TaskRow {
                    workspace_path: r.get(0)?,
                    identity: r.get(1)?,
                    key: r.get(2)?,
                })
            },
        )
        .optional()?;
    let Some(task) = task else {
        return Ok(None);
    };
    let native = match native {
        Some(db) => {
            let workspace_id = column(db, "session", "workspace_id");
            db.query_row(
                &format!("select directory, {workspace_id} from session where id=?1"),
                [id],
                |r| {
                    Ok(NativeRow {
                        directory: r.get(0)?,
                        workspace_id: r.get(1)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default()
        }
        None => NativeRow::default(),
    };
    Ok(Some((task, native)))
}

pub fn locate(tasks: &Path, native: &Path, id: &str) -> Result<Target, Failure> {
    let unreadable = Failure::NotAttempted {
        reason: "index_unreadable",
        retryable: true,
    };
    let tasks_db = Connection::open_with_flags(tasks, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| unreadable)?;
    let native_db = Connection::open_with_flags(native, OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
    let rows = read_rows(&tasks_db, native_db.as_ref(), id).map_err(|_| Failure::NotAttempted {
        reason: "index_unreadable",
        retryable: true,
    })?;
    let Some((task, native_row)) = rows else {
        return Err(Failure::NotAttempted {
            reason: "target_missing",
            retryable: false,
        });
    };
    resolve_target(&task, &native_row).ok_or(Failure::NotAttempted {
        reason: "target_not_absolute",
        retryable: false,
    })
}

async fn receipt(conn: &mut ZcodeConnection, id: &str, t: &Target) -> Result<(), Failure> {
    let ack = conn
        .request(CHANNEL, "archiveTask", json!([params_for(t, id)]), IO)
        .await
        .map_err(|e| rpc_failure(&e))?;
    if !ack_confirms(&ack.payload, id, t) {
        return Err(Failure::Unknown("ack_identity_mismatch"));
    }
    let list = conn
        .request(CHANNEL, "listArchivedTasks", json!([workspace(t)]), IO)
        .await
        .map_err(|_| Failure::Unknown("archived_list_unavailable"))?;
    if list_confirms(&list.payload, id, t) {
        Ok(())
    } else {
        Err(Failure::Unknown("not_in_archived_list"))
    }
}

/// Edge entry used by the AHAP observer. Reads the index read-only, then asks
/// the native task service to archive and confirms through its archived list.
pub async fn archive(
    instance: ZcodeInstance,
    tasks: &Path,
    native: &Path,
    id: Option<&str>,
) -> Result<Value, Fault> {
    let id = id.filter(|s| valid_id(s)).ok_or(INVALID_ID)?;
    let target = locate(tasks, native, id).map_err(|f| fault(&f))?;
    let mut conn = ZcodeConnection::open(instance).await.map_err(|_| {
        fault(&Failure::NotAttempted {
            reason: "runtime_unavailable",
            retryable: true,
        })
    })?;
    let result = receipt(&mut conn, id, &target).await;
    let _ = conn.close().await;
    result.map(|()| archived(id)).map_err(|f| fault(&f))
}
