//! Edge for the official supervisor's read-only control socket and the native
//! lineage read. It sends, reads and queries; every decision lives in
//! `official_running`.
use super::official_running::{Running, Unavailable};
#[cfg(unix)]
use super::official_running::{self as decide, Lineage, Task};
use chrono::Utc;
#[cfg(unix)]
use rusqlite::{Connection, OpenFlags};
#[cfg(unix)]
use serde_json::{Value, json};
#[cfg(unix)]
use std::io::{ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
#[cfg(unix)]
use std::sync::mpsc;
#[cfg(unix)]
use std::time::{Duration, Instant, SystemTime};

#[cfg(all(test, unix))]
mod tests;

/// One absolute budget for the whole request: connect, write and read.
#[cfg(unix)]
const DEADLINE: Duration = Duration::from_millis(1500);
#[cfg(unix)]
const LIMIT: usize = 1024 * 1024;

/// Reads the proven running tasks of the ready official runtime under `server_root`.
/// Any failure is `Err`, and the caller keeps the observed rows unchanged.
#[cfg(unix)]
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

#[cfg(not(unix))]
pub fn read(_: &Path, _: &Path) -> Result<Running, Unavailable> {
    // No verified native control-socket transport on this platform. The
    // existing caller keeps actual observed rows without a running overlay.
    Err(Unavailable::Transport)
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

#[cfg(unix)]
fn call(socket: &Path, command: &str) -> Result<Value, Unavailable> {
    let id = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    );
    let deadline = Instant::now() + DEADLINE;
    let stream = connect_by(socket, deadline)?;
    let request = format!("{}\n", json!({"id": id, "command": command}));
    write_by(&stream, request.as_bytes(), deadline)?;
    let line = read_line_by(&stream, deadline)?;
    let value: Value = serde_json::from_slice(&line).map_err(|_| Unavailable::Rejected)?;
    decide::reply(&value, &id)
}

/// Time left until `deadline`, or `None` once it has passed.
#[cfg(unix)]
fn budget(deadline: Instant, now: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(now)
        .filter(|left| !left.is_zero())
}

/// The bytes through the first newline, or `None` while the line is incomplete.
#[cfg(unix)]
fn framed(buffer: &[u8]) -> Option<&[u8]> {
    buffer
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|end| &buffer[..=end])
}

/// `connect` has no timeout of its own, so it runs on a helper thread and the
/// caller stops waiting at the deadline. A connect that outlives the deadline
/// drops its stream when it finally completes.
#[cfg(unix)]
fn connect_by(socket: &Path, deadline: Instant) -> Result<UnixStream, Unavailable> {
    let left = budget(deadline, Instant::now()).ok_or(Unavailable::Transport)?;
    let (tx, rx) = mpsc::channel();
    let path = socket.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(UnixStream::connect(path));
    });
    rx.recv_timeout(left)
        .map_err(|_| Unavailable::Transport)?
        .map_err(|_| Unavailable::Transport)
}

#[cfg(unix)]
fn write_by(stream: &UnixStream, bytes: &[u8], deadline: Instant) -> Result<(), Unavailable> {
    let mut sent = 0;
    while sent < bytes.len() {
        let left = budget(deadline, Instant::now()).ok_or(Unavailable::Transport)?;
        stream
            .set_write_timeout(Some(left))
            .map_err(|_| Unavailable::Transport)?;
        match (&*stream).write(&bytes[sent..]) {
            Ok(0) => return Err(Unavailable::Transport),
            Ok(n) => sent += n,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(Unavailable::Transport),
        }
    }
    Ok(())
}

/// Reads until a newline arrives, the size limit is hit, or the deadline passes.
/// Each read is bounded by what is left, so a slow trickle cannot extend it.
#[cfg(unix)]
fn read_line_by(stream: &UnixStream, deadline: Instant) -> Result<Vec<u8>, Unavailable> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    while framed(&buffer).is_none() && buffer.len() < LIMIT {
        let left = budget(deadline, Instant::now()).ok_or(Unavailable::Transport)?;
        stream
            .set_read_timeout(Some(left))
            .map_err(|_| Unavailable::Transport)?;
        let room = (LIMIT - buffer.len()).min(chunk.len());
        match (&*stream).read(&mut chunk[..room]) {
            Ok(0) => break,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(Unavailable::Transport),
        }
    }
    framed(&buffer)
        .map(<[u8]>::to_vec)
        .ok_or(Unavailable::Transport)
}

/// Native lineage for the listed tasks. Missing or unreadable lineage is empty:
/// it marks the parent unknown and never erases the running proof.
#[cfg(unix)]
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

#[cfg(all(test, not(unix)))]
#[test]
fn absent_control_transport_does_not_fabricate_running_tasks() {
    assert_eq!(read(Path::new("not-a-socket"), Path::new("not-a-database")).err(),
        Some(Unavailable::Transport));
}
