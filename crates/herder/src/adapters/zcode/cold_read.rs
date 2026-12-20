//! Effect edge of the ZCode cold Queue read. One read-only SQLite transaction and
//! one existing-only `readSession` probe; every decision lives in `cold_continuation`.
use super::cold_continuation::{
    self, Failure, MAX_ROWS, Persisted, Preflight, Probe, Row, Size, Sizes,
};
use super::connection::{ZcodeConnection, ZcodeConnectionError, ZcodeInstance};
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

#[cfg(test)]
pub(crate) mod tests;

const PROBE_LIMIT: Duration = Duration::from_secs(5);
const LOCK_WAIT: Duration = Duration::from_secs(1);
const AGENT: &str = "zcode-agent";

/// Hold source for the cold read. Presence asserts that this same process also
/// serves queue send with cold restore; the read never advertises the contract alone.
/// `None` from `held` means the hold is unknown and the continuation fails open.
pub struct ColdQueue {
    pub held: Box<dyn Fn(&str) -> Option<bool> + Send + Sync>,
}

const SESSION: &str = "SELECT id,directory,workspace_id,revert,time_deleted,permission,last_outcome,time_updated FROM session WHERE id=?1";
const INPUTS: &str = "SELECT id,kind,status,status_reason,promoted_message_id,admitted_sequence,promoted_sequence,time_updated FROM session_input WHERE session_id=?1 ORDER BY admitted_sequence,id";
const TURNS: &str = "SELECT turn_id,user_message_id,status,started_at,completed_at,cancelled_by_user,model_request_count,model_retry_count,tool_call_count FROM turn_usage WHERE session_id=?1 ORDER BY started_at,turn_id";
const PRESENCE: &str = "SELECT owner_id,process_id FROM session_runtime_presence WHERE session_id=?1 ORDER BY owner_id";
const TARGETS: &str = "SELECT target_id,status,active_input_id,active_run_started_at,active_run_last_seen_at FROM session_target WHERE session_id=?1 ORDER BY target_id";
const MODEL_REQUESTS: &str = "SELECT id,turn_id,status,started_at,completed_at FROM model_usage WHERE session_id=?1 ORDER BY started_at,id";
const TOOLS: &str = "SELECT id,turn_id,status,started_at,completed_at FROM tool_usage WHERE session_id=?1 ORDER BY started_at,id";
const MODEL_ROWS: &str =
    "SELECT data FROM session_entry WHERE session_id=?1 AND type='runtime/model_selection'";
const MESSAGES: &str = "SELECT id,sequence,time_created,time_updated,data FROM message WHERE session_id=?1 ORDER BY sequence,id";
const PARTS: &str = "SELECT id,message_id,sequence,time_created,time_updated,data FROM part WHERE session_id=?1 ORDER BY message_id,sequence,id";
const MODEL_SIZE: &str = "SELECT COUNT(*),COALESCE(SUM(LENGTH(CAST(data AS BLOB))),0) FROM session_entry WHERE session_id=?1 AND type='runtime/model_selection'";
const MESSAGE_SIZE: &str =
    "SELECT COUNT(*),COALESCE(SUM(LENGTH(CAST(data AS BLOB))),0) FROM message WHERE session_id=?1";
const PART_SIZE: &str =
    "SELECT COUNT(*),COALESCE(SUM(LENGTH(CAST(data AS BLOB))),0) FROM part WHERE session_id=?1";

/// Column values as JSON. Blobs keep their exact bytes in hex so the fingerprint
/// still changes when they do, and they never satisfy a text check.
fn json_of(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => {
            json!({"blob": b.iter().map(|x| format!("{x:02x}")).collect::<String>()})
        }
    }
}

/// Fetch at most `MAX_ROWS + 1` rows: one extra row is enough for the pure bound check.
fn query(db: &Connection, sql: &str, session: &str) -> rusqlite::Result<Vec<Row>> {
    let bounded = format!("{sql} LIMIT {}", MAX_ROWS + 1);
    let mut stmt = db.prepare(&bounded)?;
    let names: Vec<String> = stmt.column_names().iter().map(|n| n.to_string()).collect();
    let mut rows = stmt.query([session])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut map = Row::new();
        for (index, name) in names.iter().enumerate() {
            map.insert(name.clone(), json_of(row.get_ref(index)?));
        }
        out.push(map);
    }
    Ok(out)
}

fn size(db: &Connection, sql: &str, session: &str) -> rusqlite::Result<Size> {
    db.query_row(sql, [session], |row| {
        Ok(Size {
            rows: row.get(0)?,
            bytes: row.get(1)?,
        })
    })
}

/// Exact read transaction over the native store. Sizes are measured first and the
/// content is fetched only when the pure gate passes. Any SQL failure is a source failure.
pub fn read_persisted(db_path: &Path, session: &str) -> Result<Persisted, Failure> {
    let open = || -> rusqlite::Result<Result<Persisted, Failure>> {
        let db = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(LOCK_WAIT)?;
        db.execute_batch("BEGIN")?;
        let sizes = Sizes {
            model: size(&db, MODEL_SIZE, session)?,
            messages: size(&db, MESSAGE_SIZE, session)?,
            parts: size(&db, PART_SIZE, session)?,
        };
        if let Err(code) = cold_continuation::size_gate(sizes) {
            db.execute_batch("ROLLBACK")?;
            return Ok(Err(code));
        }
        let read = |sql: &str| query(&db, sql, session);
        let persisted = Persisted {
            session: read(SESSION)?.into_iter().next(),
            inputs: read(INPUTS)?,
            turns: read(TURNS)?,
            presence: read(PRESENCE)?,
            targets: read(TARGETS)?,
            model_requests: read(MODEL_REQUESTS)?,
            tools: read(TOOLS)?,
            model_rows: read(MODEL_ROWS)?,
            messages: read(MESSAGES)?,
            parts: read(PARTS)?,
        };
        db.execute_batch("COMMIT")?;
        Ok(Ok(persisted))
    };
    open().unwrap_or(Err(Failure::SourceUnavailable))
}

/// Eligibility proof for one session. The native store is opened read-only.
pub fn preflight(db_path: &Path, session: &str) -> Result<Preflight, Failure> {
    cold_continuation::preflight(session, &read_persisted(db_path, session)?)
}

/// Raw existing-only `readSession` payload for the handoff. A remote error keeps its text,
/// so `probe_from_remote_error` can name `runtime_not_ready`; any other failure is opaque.
pub async fn read_live(
    instance: ZcodeInstance,
    workspace: &str,
    session: &str,
) -> Result<Value, String> {
    let Ok(mut conn) = ZcodeConnection::open(instance).await else {
        return Err(UNAVAILABLE.into());
    };
    let args = json!([{"workspacePath":workspace,"workspaceKey":workspace,"workspaceIdentity":workspace,
        "sessionId":session,"runtimePolicy":"existing-only","messageLimit":1}]);
    let result = conn.request(AGENT, "readSession", args, PROBE_LIMIT).await;
    let _ = conn.close().await;
    match result {
        Ok(response) => Ok(response.payload),
        Err(ZcodeConnectionError::RemoteRpcError(message)) => Err(message),
        Err(_) => Err(UNAVAILABLE.into()),
    }
}

const UNAVAILABLE: &str = "native_unavailable";

/// Existing-only probe of the live runtime. Opens no workspace and loads nothing.
pub async fn probe_live(instance: ZcodeInstance, workspace: &str, session: &str) -> Probe {
    let Ok(mut conn) = ZcodeConnection::open(instance).await else {
        return Probe::Unavailable;
    };
    let args = json!([{"workspacePath":workspace,"workspaceKey":workspace,"workspaceIdentity":workspace,
        "sessionId":session,"runtimePolicy":"existing-only","messageLimit":1}]);
    let result = conn.request(AGENT, "readSession", args, PROBE_LIMIT).await;
    let _ = conn.close().await;
    match result {
        Ok(response) => cold_continuation::probe_from_payload(session, &response.payload),
        Err(ZcodeConnectionError::RemoteRpcError(message)) => {
            cold_continuation::probe_from_remote_error(&message)
        }
        Err(_) => Probe::Unavailable,
    }
}
