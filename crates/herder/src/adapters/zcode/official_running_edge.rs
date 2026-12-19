//! Edge for the official supervisor's read-only control socket and the native
//! lineage read. It sends, reads and queries; every decision lives in
//! `official_running`.
use super::official_running::{self as decide, Lineage, Running, Task, Unavailable};
use chrono::Utc;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, SystemTime};

#[cfg(test)]
mod tests;

const DEADLINE: Duration = Duration::from_millis(1500);
const LIMIT: u64 = 1024 * 1024;

/// Reads the proven running tasks of the ready official runtime under `server_root`.
/// Any failure is `Err`, and the caller keeps the observed rows unchanged.
pub fn read(server_root: &Path, native: &Path) -> Result<Running, Unavailable> {
    let socket = server_root.join("run").join("control.sock");
    let before = call(&socket, "status")?;
    let proof = decide::ready(&before)?;
    let raw_tasks = call(&socket, "running-tasks")?;
    let after = call(&socket, "status")?;
    let tasks = decide::tasks(&raw_tasks)?;
    let lineage = lineage(native, &tasks);
    decide::decide(proof, tasks, &after, &lineage, now_ms())
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn call(socket: &Path, command: &str) -> Result<Value, Unavailable> {
    let id = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    );
    let mut stream = UnixStream::connect(socket).map_err(|_| Unavailable::Transport)?;
    stream
        .set_read_timeout(Some(DEADLINE))
        .and_then(|()| stream.set_write_timeout(Some(DEADLINE)))
        .map_err(|_| Unavailable::Transport)?;
    let request = format!("{}\n", json!({"id": id, "command": command}));
    stream
        .write_all(request.as_bytes())
        .map_err(|_| Unavailable::Transport)?;
    let mut line = Vec::new();
    BufReader::new((&stream).take(LIMIT))
        .read_until(b'\n', &mut line)
        .map_err(|_| Unavailable::Transport)?;
    if line.last() != Some(&b'\n') {
        return Err(Unavailable::Transport);
    }
    let value: Value = serde_json::from_slice(&line).map_err(|_| Unavailable::Rejected)?;
    decide::reply(&value, &id)
}

/// Native lineage for the listed tasks. Missing or unreadable lineage is empty:
/// it marks the parent unknown and never erases the running proof.
fn lineage(native: &Path, tasks: &[Task]) -> Vec<Lineage> {
    if tasks.is_empty() {
        return vec![];
    }
    let ids: Vec<&str> = tasks.iter().map(|task| task.session_id.as_str()).collect();
    let query = || -> rusqlite::Result<Vec<Lineage>> {
        let db = Connection::open_with_flags(native, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut stmt = db.prepare(
            "select id,parent_id,directory from session where id in (select value from json_each(?1))",
        )?;
        let rows = stmt.query_map([json!(ids).to_string()], |row| {
            Ok(Lineage {
                session_id: row.get(0)?,
                parent_id: row.get(1)?,
                directory: row.get(2)?,
            })
        })?;
        rows.collect()
    };
    query().unwrap_or_default()
}
