//! Advisory FIFO leases. The two JSONL files are authoritative; readers never
//! need a database or the daemon. All times are Unix seconds.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub use crate::domain::lease_holder::{HolderInfo, is_orphan};
fn local_host() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_owned())
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default()
}
fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return true };
    // SAFETY: signal 0 only probes for existence.
    unsafe { libc::kill(pid, 0) == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
}
fn entry_orphaned(e: &Entry) -> bool {
    let host = local_host();
    let alive = e.info.as_ref().and_then(|i| i.pid).is_none_or(pid_alive);
    is_orphan(e.info.as_ref(), &host, alive)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub queue_id: String,
    pub session_id: String,
    pub enqueued_at: u64,
    pub ttl: u64,
    #[serde(default)]
    heartbeat_at: Option<u64>,
    #[serde(default)]
    granted_at: Option<u64>,
    #[serde(default)]
    attempts: u8,
    #[serde(default)]
    retry_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<HolderInfo>,
}
impl Entry {
    /// Entry of a release owner: its harness, host and pid are the holder info.
    pub fn for_owner(
        owner: &super::project_release_bridge::ReleaseOwner,
        id: String,
        ttl: u64,
        now: u64,
    ) -> Self {
        Self::new(owner.native_session_id.clone(), id, ttl, now).with_info(HolderInfo {
            purpose: None,
            harness: Some(owner.harness.clone()),
            host: Some(owner.host_id.clone()),
            // No pid: the canonical release claim outlives the process, so a
            // dead pid must not drop this entry from the queue on its own.
            pid: None,
        })
    }
    pub fn with_info(mut self, info: HolderInfo) -> Self {
        self.info = Some(info).filter(|i| !i.is_empty());
        self
    }
    pub fn new(session: String, id: String, ttl: u64, now: u64) -> Self {
        Self {
            queue_id: id,
            session_id: session,
            enqueued_at: now,
            ttl,
            heartbeat_at: None,
            granted_at: None,
            attempts: 0,
            retry_at: None,
            info: None,
        }
    }
    fn expiry(&self) -> u64 {
        self.heartbeat_at
            .or(self.granted_at)
            .unwrap_or(self.enqueued_at)
            .saturating_add(self.ttl)
    }
    fn view(&self, position: usize, now: u64) -> Value {
        json!({"session_id": self.session_id, "queue_id": self.queue_id, "position": position,
            "ahead": position, "ttl": self.ttl, "expires_at": self.expiry(), "heartbeat_at": self.heartbeat_at,
            "notification_pending": self.retry_at.is_some() && self.attempts < 3, "notification_attempts":self.attempts, "age_seconds": now.saturating_sub(self.granted_at.unwrap_or(self.enqueued_at)),
            "holder_info": self.info})
    }
}

#[derive(Default, PartialEq, Eq)]
struct Queue {
    holder: Option<Entry>,
    waiting: VecDeque<Entry>,
}
impl Queue {
    /// Fail open for dead holders: drop entries whose process is gone instead
    /// of waiting out the TTL. Returns what was dropped, for the response.
    fn reap(&mut self, orphaned: &dyn Fn(&Entry) -> bool, now: u64) -> Vec<Value> {
        let mut reaped = Vec::new();
        if self.holder.as_ref().is_some_and(orphaned) {
            reaped.extend(self.holder.take().map(|e| e.view(0, now)));
        }
        self.waiting.retain(|e| {
            let dead = orphaned(e);
            if dead {
                reaped.push(e.view(1, now));
            }
            !dead
        });
        reaped
    }
    fn advance(&mut self, now: u64) {
        self.holder = self.holder.take().filter(|e| e.expiry() > now);
        let mut ids = HashSet::new();
        let mut sessions = HashSet::new();
        if let Some(e) = &self.holder {
            ids.insert(e.queue_id.clone());
            sessions.insert(e.session_id.clone());
        }
        self.waiting.retain(|e| {
            e.expiry() > now
                && ids.insert(e.queue_id.clone())
                && sessions.insert(e.session_id.clone())
        });
        if self.holder.is_none()
            && let Some(mut e) = self.waiting.pop_front()
        {
            e.granted_at = Some(now);
            e.heartbeat_at = Some(now);
            e.retry_at = Some(now);
            self.holder = Some(e);
        }
    }
    fn run(&mut self, op: Operation, now: u64) -> Value {
        self.advance(now);
        match op {
            Operation::Acquire(mut entry) => {
                if entry.ttl == 0 || entry.session_id.is_empty() || entry.queue_id.is_empty() {
                    return json!({"error":"invalid_lease_request"});
                }
                if let Some((pos, e)) = self
                    .holder
                    .iter()
                    .chain(&self.waiting)
                    .enumerate()
                    .find(|(_, e)| e.session_id == entry.session_id)
                {
                    let mut result = disposition(e, pos, now);
                    if pos > 0 {
                        result["held_by"] = json!(self.holder.as_ref().map(|h| h.view(0, now)));
                    }
                    return result;
                }
                if self.holder.is_none() {
                    entry.granted_at = Some(now);
                    let result = disposition(&entry, 0, now);
                    self.holder = Some(entry);
                    result
                } else {
                    let mut result = disposition(&entry, self.waiting.len() + 1, now);
                    // A refused caller must see who it is waiting for.
                    result["held_by"] = json!(self.holder.as_ref().map(|e| e.view(0, now)));
                    self.waiting.push_back(entry);
                    result
                }
            }
            Operation::Release(session) => {
                if self
                    .holder
                    .as_ref()
                    .is_some_and(|e| e.session_id == session)
                {
                    self.holder = None;
                    self.advance(now);
                }
                json!({"status":"released"})
            }
            Operation::Renew(session, ttl) => {
                if let Some(e) = &mut self.holder
                    && e.session_id == session
                {
                    e.ttl = ttl;
                    e.heartbeat_at = Some(now);
                    disposition(e, 0, now)
                } else {
                    json!({"status":"absent"})
                }
            }
            Operation::Heartbeat(session) => {
                if let Some((pos, e)) = self
                    .holder
                    .iter_mut()
                    .chain(&mut self.waiting)
                    .enumerate()
                    .find(|(_, e)| e.session_id == session)
                {
                    e.heartbeat_at = Some(now);
                    disposition(e, pos, now)
                } else {
                    json!({"status":"absent"})
                }
            }
            Operation::Cancel(id) => {
                self.waiting.retain(|e| e.queue_id != id);
                json!({"status":"cancelled"})
            }
            Operation::Status => json!({"holder":self.holder.as_ref().map(|e|e.view(0,now)),
                "queue":self.waiting.iter().enumerate().map(|(i,e)| e.view(i+1,now)).collect::<Vec<_>>() }),
            Operation::TakeNotification(id) => {
                if let Some(e) = &mut self.holder
                    && e.queue_id == id
                    && e.retry_at.is_some_and(|t| t <= now)
                    && e.attempts < 3
                {
                    e.attempts += 1;
                    e.retry_at = Some(now.saturating_add(30));
                    return json!({"grant":e});
                }
                Value::Null
            }
            Operation::Confirm(id) => {
                if let Some(e) = &mut self.holder
                    && e.queue_id == id
                {
                    e.retry_at = None;
                }
                Value::Null
            }
        }
    }
}
fn disposition(e: &Entry, pos: usize, now: u64) -> Value {
    let mut result = e.view(pos, now);
    result["status"] = json!(if pos == 0 { "granted" } else { "queued" });
    result
}

/// The queue operation behind `resource_acquire`.
pub fn acquire_op(holder: &str, ttl: Option<u64>, info: Option<&HolderInfo>, now: std::time::Duration) -> Operation {
    let id = format!("q-{}-{}", std::process::id(), now.as_nanos());
    let entry = Entry::new(holder.to_owned(), id, ttl.unwrap_or(300), now.as_secs());
    Operation::Acquire(info.cloned().map_or(entry.clone(), |i| entry.with_info(i)))
}

pub enum Operation {
    Acquire(Entry),
    Heartbeat(String),
    Renew(String, u64),
    Release(String),
    Cancel(String),
    Status,
    TakeNotification(String),
    Confirm(String),
}

pub fn directory() -> PathBuf {
    std::env::var_os("HERDER_LEASE_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            std::env::home_dir()
                .unwrap_or_else(|| PathBuf::from("/nonexistent"))
                .join(".herder/leases")
        })
}
// Percent-encode bytes other than portable filename characters, including '%'.
fn basename(resource: &str) -> String {
    resource
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
pub fn files(dir: &Path, resource: &str) -> Value {
    let name = basename(resource);
    json!({"lease":dir.join(format!("{name}.lease")), "queue":dir.join(format!("{name}.queue"))})
}
fn read(path: &Path, warnings: &mut Vec<String>) -> io::Result<VecDeque<Entry>> {
    let data = match fs::read(path) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(VecDeque::new()),
        Err(e) => return Err(e),
    };
    let mut entries = VecDeque::new();
    for (i, line) in data
        .split(|b| *b == b'\n')
        .enumerate()
        .filter(|(_, line)| !line.is_empty())
    {
        match serde_json::from_slice::<Entry>(line) {
            Ok(e) if !e.session_id.is_empty() && !e.queue_id.is_empty() && e.ttl > 0 => {
                entries.push_back(e)
            }
            _ => warnings.push(format!(
                "skipped malformed record in {} line {}",
                path.display(),
                i + 1
            )),
        }
    }
    Ok(entries)
}
fn replace<'a>(path: &Path, entries: impl Iterator<Item = &'a Entry>) -> io::Result<()> {
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().unwrap().to_string_lossy()
    ));
    let mut output = OpenOptions::new()
        .write(true)
        .truncate(true)
        .create(true)
        .mode(0o600)
        .open(&tmp)?;
    for entry in entries {
        serde_json::to_writer(&mut output, entry)?;
        output.write_all(b"\n")?;
    }
    output.sync_all()?;
    fs::rename(tmp, path)
}
pub fn apply(dir: &Path, resource: &str, op: Operation, now: u64) -> Value {
    apply_importing(dir, resource, op, now, None, |_| true, false)
}
// The legacy bridge materializes its existing proof while holding the same
// scheduling lock. A rejected proof or busy canonical claim cannot publish a grant.
// Bridge acquisitions wait for the lock: a contended fence counter must not fail open.
pub(super) fn apply_with(
    dir: &Path,
    resource: &str,
    op: Operation,
    now: u64,
    decide: impl FnOnce(&mut Value) -> bool,
) -> Value {
    apply_importing(dir, resource, op, now, None, decide, true)
}

pub(super) fn open_lock(dir: &Path, resource: &str) -> io::Result<fs::File> {
    fs::create_dir_all(dir)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(format!("{}.lock", basename(resource))))
}

fn apply_importing(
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
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        if wait_for_lock {
            lock.lock()?;
        } else {
            loop {
                match lock.try_lock() {
                    Ok(()) => break,
                    Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(std::time::Duration::from_millis(5))
                    }
                    Err(error) => return Err(error.into()),
                }
            }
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
        eprintln!("lease unavailable_proceeding: {:?} {}", e.kind(), paths);
        json!({"lease":"unavailable_proceeding"})
    });
    for w in &warnings {
        eprintln!("{w}");
    }
    response["files"] = paths;
    if !warnings.is_empty() {
        response["warnings"] = json!(warnings);
    }
    response
}

pub fn resources(dir: &Path) -> io::Result<Vec<String>> {
    let mut result = HashSet::new();
    for entry in fs::read_dir(dir)? {
        let file = entry?.file_name();
        let Some(stem) = file.to_str().and_then(|s| {
            s.strip_suffix(".queue")
                .or_else(|| s.strip_suffix(".lease"))
        }) else {
            continue;
        };
        let mut bytes = Vec::new();
        let mut input = stem.bytes();
        while let Some(b) = input.next() {
            if b == b'%' {
                let hex: Vec<u8> = input.by_ref().take(2).collect();
                let Some(value) = std::str::from_utf8(&hex)
                    .ok()
                    .and_then(|s| u8::from_str_radix(s, 16).ok())
                else {
                    break;
                };
                bytes.push(value);
            } else {
                bytes.push(b);
            }
        }
        if let Ok(resource) = String::from_utf8(bytes)
            && basename(&resource) == stem
        {
            result.insert(resource);
        }
    }
    Ok(result.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn acquire(id: &str, ttl: u64, now: u64) -> Operation {
        Operation::Acquire(Entry::new(id.into(), format!("q-{id}"), ttl, now))
    }
    fn info(host: &str, pid: u32) -> HolderInfo {
        HolderInfo { purpose: Some("deploy".into()), harness: Some("opencode".into()), host: Some(host.into()), pid: Some(pid) }
    }
    #[test]
    fn orphan_decision_is_pure_and_fails_open() {
        let i = info("h", 7);
        assert!(is_orphan(Some(&i), "h", false));
        assert!(!is_orphan(Some(&i), "h", true));
        assert!(!is_orphan(Some(&i), "other", false), "remote holder is never reaped");
        assert!(!is_orphan(None, "h", false));
        assert!(!is_orphan(Some(&HolderInfo { pid: Some(7), ..Default::default() }), "h", false));
    }
    #[test]
    fn status_shows_who_holds_and_reap_frees_dead_holder() {
        let mut q = Queue::default();
        let a = Entry::new("a".into(), "q-a".into(), 600, 1).with_info(info("h", 1));
        q.run(Operation::Acquire(a), 1);
        q.run(acquire("b", 600, 2), 2);
        let st = q.run(Operation::Status, 3);
        assert_eq!(st["holder"]["holder_info"]["purpose"], "deploy");
        assert_eq!(st["holder"]["holder_info"]["harness"], "opencode");
        let queued = q.run(acquire("c", 600, 2), 2);
        assert_eq!(queued["held_by"]["holder_info"]["harness"], "opencode");
        let again = q.run(acquire("c", 600, 3), 3);
        assert_eq!(again["held_by"]["holder_info"]["harness"], "opencode");
        let reaped = q.reap(&|e| e.session_id == "a", 4);
        assert_eq!(reaped.len(), 1);
        assert_eq!(reaped[0]["holder_info"]["pid"], 1);
        let st = q.run(Operation::Status, 5);
        assert_eq!(st["holder"]["session_id"], "b");
    }
    #[test]
    fn fifo_release_retries_and_cancel() {
        let mut q = Queue::default();
        for (i, s) in ["a", "b", "c"].into_iter().enumerate() {
            assert_eq!(q.run(acquire(s, 20, 1), 1)["position"], i);
            assert_eq!(q.run(acquire(s, 20, 2), 2)["position"], i);
        }
        q.run(Operation::Cancel("q-c".into()), 3);
        for _ in 0..2 {
            q.run(Operation::Release("a".into()), 4);
        }
        let state = q.run(Operation::Status, 5);
        assert_eq!(state["holder"]["session_id"], "b");
        assert_eq!(state["holder"]["age_seconds"], 1);
        assert_eq!(state["queue"], json!([]));
    }
    #[test]
    fn ttl_heartbeat_and_dead_waiters() {
        let mut q = Queue::default();
        q.run(acquire("a", 10, 0), 0);
        q.run(acquire("b", 3, 0), 0);
        q.run(acquire("c", 12, 0), 0);
        q.run(Operation::Heartbeat("a".into()), 5);
        q.run(Operation::Heartbeat("c".into()), 8);
        assert_eq!(q.run(Operation::Status, 14)["holder"]["session_id"], "a");
        assert_eq!(q.run(Operation::Status, 15)["holder"]["session_id"], "c");
    }
    #[test]
    fn unknown_grant_ack_retries_same_id_then_stops() {
        let mut q = Queue::default();
        q.run(acquire("a", 1000, 0), 0);
        q.run(acquire("b", 1000, 0), 0);
        q.run(Operation::Release("a".into()), 1);
        for t in [1, 31, 61] {
            assert_eq!(
                q.run(Operation::TakeNotification("q-b".into()), t)["grant"]["queue_id"],
                "q-b"
            );
            assert!(
                q.run(Operation::TakeNotification("q-b".into()), t)
                    .is_null()
            );
        }
        assert!(
            q.run(Operation::TakeNotification("q-b".into()), 91)
                .is_null()
        );
        assert_eq!(q.run(Operation::Status, 91)["holder"]["session_id"], "b");
    }
    #[test]
    fn disk_round_trip_offline_append_and_restart() {
        let dir = std::env::temp_dir().join(format!("lease-file-restart-{}", std::process::id()));
        let run = |op| apply(&dir, "deploy/one", op, 1);
        let paths = run(acquire("alice", 99, 1))["files"].clone();
        let path = Path::new(paths["queue"].as_str().unwrap());
        let entry = Entry::new("bob".into(), "offline".into(), 99, 1);
        let mut append = OpenOptions::new().append(true).open(path).unwrap();
        writeln!(append, "broken").unwrap();
        for _ in 0..2 {
            writeln!(append, "{}", serde_json::to_string(&entry).unwrap()).unwrap();
        }
        let result = run(Operation::Status);
        assert_eq!(result["queue"][0]["position"], 1);
        assert_eq!(result["queue"].as_array().unwrap().len(), 1);
        assert_eq!(result["warnings"].as_array().unwrap().len(), 1);
        assert_eq!(read(path, &mut vec![]).unwrap()[0], entry);
        run(Operation::Release("alice".into()));
        assert_eq!(
            run(Operation::TakeNotification("offline".into()))["grant"]["session_id"],
            "bob"
        );
        run(Operation::Confirm("offline".into()));
        assert_eq!(
            run(Operation::Status)["holder"]["notification_pending"],
            false
        );
        assert_eq!(resources(&dir).unwrap(), vec!["deploy/one"]);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn busy_lock_returns_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let lock = OpenOptions::new().read(true).write(true).create_new(true)
            .open(dir.path().join("rollout.lock")).unwrap();
        lock.lock().unwrap();
        assert_eq!(
            apply(dir.path(), "rollout", acquire("one", 100, 0), 0)["lease"],
            "unavailable_proceeding"
        );
    }
    #[test]
    fn concurrent_writers_observe_a_single_holder() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let barrier = std::sync::Barrier::new(8);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let results = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|i| {
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        apply_importing(dir, "rollout", acquire(&i.to_string(), 100, now), now, None, |_| true, true)
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|t| t.join().unwrap()["position"].as_u64().unwrap())
                .collect::<Vec<_>>()
        });
        let mut positions = results;
        positions.sort_unstable();
        assert_eq!(positions, (0..8).collect::<Vec<_>>());
    }
    #[test]
    fn malformed_holder_is_reported_without_overwriting_it() {
        let dir = std::env::temp_dir().join(format!("lease-corrupt-holder-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("rollout.lease"), "broken").unwrap();
        let result = apply(&dir, "rollout", acquire("one", 100, 1), 1);
        assert_eq!(result["lease"], "unavailable_proceeding");
        assert_eq!(result["files"], files(&dir, "rollout"));
        assert_eq!(result["warnings"].as_array().unwrap().len(), 1);
        assert_eq!(
            fs::read_to_string(dir.join("rollout.lease")).unwrap(),
            "broken"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn store_failure_has_absolute_paths() {
        let dir = std::env::current_exe().unwrap().join("impossible");
        let result = apply(&dir, "deploy", Operation::Status, 1);
        assert_eq!(result["lease"], "unavailable_proceeding");
        assert_eq!(result["files"], files(&dir, "deploy"));
    }
}

/// Compatibility input is local stdin. The old ledger contributes only an
/// initial holder, and an empty .lease file records a completed import.
#[derive(Deserialize)]
pub struct CompatibilityRequest {
    resource: String,
    action: String,
    session: Option<String>,
    ttl: u64,
    now: u64,
    id: String,
    legacy: Option<Entry>,
}
pub fn compatibility(request: CompatibilityRequest) -> Value {
    let session = request.session.unwrap_or_default();
    let op = match request.action.as_str() {
        "acquire" => Operation::Acquire(Entry::new(session, request.id, request.ttl, request.now)),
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
