//! Applying queue operations to resource files, and the compatibility surface.

use super::liveness::*;
use super::storage::*;
use super::types::*;
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub fn apply(dir: &Path, resource: &str, op: Operation, now: u64) -> Value {
    apply_importing(dir, resource, op, now, None, |_| true, false)
}
// The legacy bridge materializes its existing proof while holding the same
// scheduling lock. A rejected proof or busy canonical claim cannot publish a grant.
// Bridge acquisitions wait for the lock: a contended fence counter must not fail open.
pub(in crate::application) fn apply_with(
    dir: &Path,
    resource: &str,
    op: Operation,
    now: u64,
    decide: impl FnOnce(&mut Value) -> bool,
) -> Value {
    apply_importing(dir, resource, op, now, None, decide, true)
}

/// The current holder and queue without the lock and without writing: what a
/// list shows. `None` while nobody holds or waits for the resource.
pub fn peek(dir: &Path, resource: &str, now: u64) -> Option<Value> {
    if unused(dir, resource) {
        return None;
    }
    let name = basename(resource);
    let load = |kind: &str| read(&dir.join(format!("{name}.{kind}")), &mut Vec::new());
    let (Ok(mut holders), Ok(waiting)) = (load("lease"), load("queue")) else {
        return Some(json!({"unavailable": true}));
    };
    let mut state = Queue { holder: holders.pop_front(), waiting };
    state.reap(&entry_orphaned, now);
    let view = state.run(Operation::Status, now);
    (!view["holder"].is_null()).then_some(view)
}

pub(in crate::application) fn open_lock(dir: &Path, resource: &str) -> io::Result<fs::File> {
    fs::create_dir_all(dir)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(format!("{}.lock", basename(resource))))
}

pub(super) fn apply_importing(
    dir: &Path,
    resource: &str,
    op: Operation,
    now: u64,
    legacy: Option<Entry>,
    decide: impl FnOnce(&mut Value) -> bool,
    wait_for_lock: bool,
) -> Value {
    let paths = files(dir, resource);
    let name = basename(resource);
    let mut warnings = Vec::new();
    let result = (|| -> io::Result<Value> {
        let lock = open_lock(dir, resource)?;
        // A second healthy writer should see the first writer's position.
        // Only an unresponsive lock owner turns coordination off.
        if wait_for_lock {
            lock.lock()?;
        } else {
            crate::application::lock_blip::try_lock(&lock)?;
        }
        // A caller that waited for the lock must judge TTLs by the time it got it.
        let now = if wait_for_lock {
            let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            now.max(wall.map_or(0, |d| d.as_secs()))
        } else {
            now
        };
        let lease = dir.join(format!("{name}.lease"));
        let queue = dir.join(format!("{name}.queue"));
        let mut holders = read(&lease, &mut warnings)?;
        if !warnings.is_empty() || holders.len() > 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "corrupt lease holder",
            ));
        }
        let mut state = Queue {
            holder: holders.pop_front(),
            waiting: read(&queue, &mut warnings)?,
        };
        let previous_holder = state.holder.clone();
        let previous_waiting = state.waiting.clone();
        if !lease.try_exists()? {
            state.holder = legacy;
        }
        let reaped = state.reap(&entry_orphaned, now);
        let mut result = state.run(op, now);
        if !reaped.is_empty() {
            result["reaped_orphans"] = json!(reaped);
        }
        if !decide(&mut result) {
            return Ok(result);
        }
        // Publish the holder first. A crash before queue compaction leaves one
        // duplicate which advance() reconciles using the holder's queue_id.
        if previous_holder != state.holder || !lease.exists() {
            replace(&lease, state.holder.iter())?;
        }
        if previous_waiting != state.waiting || !queue.exists() || !warnings.is_empty() {
            replace(&queue, state.waiting.iter())?;
        }
        Ok(result)
    })();
    let mut response = result.unwrap_or_else(|e| {
        crate::application::log_queue::line(format!("lease unavailable_proceeding: {:?} {}", e.kind(), paths));
        json!({"lease":"unavailable_proceeding"})
    });
    for w in &warnings {
        crate::application::log_queue::line(format!("{w}"));
    }
    response["files"] = paths;
    if !warnings.is_empty() {
        response["warnings"] = json!(warnings);
    }
    response
}

pub fn compatibility(request: CompatibilityRequest) -> Value {
    let session = request.session.unwrap_or_default();
    let op = match request.action.as_str() {
        "acquire" => Operation::Acquire(
            Entry::new(session, request.id, request.ttl, request.now)
                .with_info(request.info.unwrap_or_default()),
        ),
        "cancel" => Operation::Cancel(request.id),
        "release" => Operation::Release(session),
        "renew" => Operation::Renew(session, request.ttl),
        "check" | "status" => Operation::Status,
        _ => {
            return json!({"error":"invalid_request","files":files(&directory(),&request.resource)});
        }
    };
    apply_importing(
        &directory(),
        &request.resource,
        op,
        request.now,
        request.legacy,
        |_| true,
        false,
    )
}
