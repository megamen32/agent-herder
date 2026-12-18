//! Durable, cooperative background jobs for the native owner runtime.
//!
//! The registry is deliberately small. It persists ownership and terminal
//! evidence, turns an interrupted non-terminal job into `interrupted` on the
//! next open, and never replays work whose admission is ambiguous.

use crate::{
    auth::identity::{Caller, ConnectionIdentity},
    mcp::catalog,
};
use rmcp::model::CallToolResult;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Waiting,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl JobState {
    pub fn terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRecord {
    pub id: String,
    pub kind: String,
    pub request_key: String,
    pub state: JobState,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub owner_session_id: Option<String>,
    pub progress: u8,
    pub status_message: Option<String>,
    pub result: Option<serde_json::Value>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Store {
    jobs: Vec<JobRecord>,
}

#[derive(Debug)]
struct UnconfirmedPublication(io::Error);
impl std::fmt::Display for UnconfirmedPublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "job publication is visible but durability is unconfirmed: {}", self.0)
    }
}
impl std::error::Error for UnconfirmedPublication {}

pub(crate) fn publication_unconfirmed(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|source| source.is::<UnconfirmedPublication>())
}

pub struct JobRegistry {
    path: PathBuf,
    owned: Mutex<HashMap<String, File>>,
    #[cfg(test)]
    fail_next_directory_sync: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_next_update_load: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    last_failed_publication: Mutex<Option<Store>>,
}

impl JobRegistry {
    pub fn owner_path(database: &Path, principal: &str, node: &str, instance: &str) -> PathBuf {
        let scope = serde_json::to_vec(&(principal, node, instance)).expect("strings serialize");
        database.with_extension(format!("{}.jobs.json", hex_digest(&scope)))
    }

    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        Self::open_with_queued(path, |_| false)
    }

    pub(crate) fn open_with_queued(
        path: impl Into<PathBuf>,
        durable_queue: impl Fn(&JobRecord) -> bool,
    ) -> io::Result<Self> {
        let registry = Self {
            path: path.into(),
            owned: Mutex::default(),
            #[cfg(test)]
            fail_next_directory_sync: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_next_update_load: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            last_failed_publication: Mutex::new(None),
        };
        fs::create_dir_all(registry.path.parent().unwrap_or(Path::new(".")))?;
        let (_guard, mut store) = registry.load()?;
        let mut changed = false;
        for job in store.jobs.iter_mut().filter(|job| !job.state.terminal()) {
            if matches!(job.state, JobState::Queued | JobState::Cancelling) && durable_queue(job) {
                continue;
            }
            let owner = registry.owner_file(&job.id)?;
            match owner.try_lock() {
                Ok(()) => {
                    if job.kind == "workflow" && job.state == JobState::Cancelling {
                        continue;
                    }
                    job.updated_at_ms = now_ms();
                    if job.state == JobState::Cancelling {
                        job.state = JobState::Cancelled;
                        job.status_message =
                            Some("cancellation retained after owner restart".into());
                    } else {
                        job.state = JobState::Interrupted;
                        job.error = Some("owner exited before job completion".into());
                    }
                    changed = true;
                }
                Err(TryLockError::WouldBlock) => (),
                Err(TryLockError::Error(e)) => return Err(e),
            }
        }
        if changed {
            registry.persist(&store)?
        }
        Ok(registry)
    }

    fn owner_file(&self, id: &str) -> io::Result<File> {
        let suffix = hex_digest(id.as_bytes());
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension(format!("owner-{suffix}")))
    }

    fn load(&self) -> io::Result<(File, Store)> {
        let guard = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))?;
        guard.lock()?;
        Ok((guard, Self::read_store(&self.path)?))
    }

    fn read_store(path: &Path) -> io::Result<Store> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(invalid_store),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Store::default()),
            Err(e) => Err(e),
        }
    }

    pub(crate) fn read_job(path: &Path, id: &str) -> io::Result<Option<JobRecord>> {
        // Writers replace the whole file atomically, so routing needs no write lock.
        Ok(Self::read_store(path)?
            .jobs
            .into_iter()
            .find(|job| job.id == id))
    }

    pub fn start(
        &self,
        kind: impl Into<String>,
        request_key: impl Into<String>,
        owner_session_id: Option<String>,
    ) -> io::Result<JobRecord> {
        self.start_new(kind, request_key, owner_session_id)
            .map(|(job, _)| job)
    }

    /// `false` means a job with the same identity was already admitted and is returned unchanged.
    pub fn start_new(
        &self,
        kind: impl Into<String>,
        request_key: impl Into<String>,
        owner_session_id: Option<String>,
    ) -> io::Result<(JobRecord, bool)> {
        self.admit(kind, request_key, owner_session_id, None, |_| false)
    }

    pub(crate) fn admit(
        &self,
        kind: impl Into<String>,
        request_key: impl Into<String>,
        owner_session_id: Option<String>,
        metadata: Option<serde_json::Value>,
        conflicts: impl Fn(&JobRecord) -> bool,
    ) -> io::Result<(JobRecord, bool)> {
        let kind = kind.into();
        let request_key = request_key.into();
        if kind.is_empty() || kind.len() > 128 || request_key.is_empty() || request_key.len() > 256
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid job identity",
            ));
        }
        let (_guard, mut store) = self.load()?;
        if let Some(existing) = store
            .jobs
            .iter()
            .find(|job| job.kind == kind && job.request_key == request_key)
        {
            return Ok((existing.clone(), false));
        }
        if store.jobs.iter().any(conflicts) {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        let now = now_ms();
        let job = JobRecord {
            id: format!(
                "job-{}",
                hex_digest(&serde_json::to_vec(&(&kind, &request_key)).map_err(invalid_store)?)
            ),
            kind,
            request_key,
            state: JobState::Queued,
            created_at_ms: now,
            updated_at_ms: now,
            owner_session_id,
            progress: 0,
            status_message: None,
            result: None,
            metadata,
            error: None,
        };
        let owner = self.owner_file(&job.id)?;
        owner.try_lock().map_err(io::Error::from)?;
        store.jobs.push(job.clone());
        self.persist(&store)?;
        self.owned
            .lock()
            .map_err(lock_error)?
            .insert(job.id.clone(), owner);
        Ok((job, true))
    }

    /// Release a continuation lease only after its task has stopped. A later
    /// tick may then reconcile the visible journal rather than leave Running
    /// pinned to an owner whose checkpoint write failed.
    pub(crate) fn release_unconfirmed_claim(&self, id: &str) {
        if let Ok(mut owned) = self.owned.lock() {
            owned.remove(id);
        }
    }

    pub fn get(&self, id: &str) -> io::Result<Option<JobRecord>> {
        let (_guard, store) = self.load()?;
        Ok(store.jobs.iter().find(|job| job.id == id).cloned())
    }

    /// Check peer jobs and claim an effect-free queued job in one transaction.
    pub(crate) fn claim_queued(
        &self,
        id: &str,
        conflicts: impl Fn(&JobRecord) -> bool,
        activate: impl FnOnce(&mut JobRecord),
    ) -> io::Result<bool> {
        let (_guard, mut store) = self.load()?;
        let Some(index) = store.jobs.iter().position(|job| job.id == id) else {
            return Ok(false);
        };
        if store.jobs[index].state != JobState::Queued
            || store.jobs.iter().any(|job| job.id != id && conflicts(job))
        {
            return Ok(false);
        }
        let mut owned = self.owned.lock().map_err(lock_error)?;
        if !owned.contains_key(id) {
            let owner = self.owner_file(id)?;
            match owner.try_lock() {
                Ok(()) => {
                    owned.insert(id.to_owned(), owner);
                }
                Err(TryLockError::WouldBlock) => return Ok(false),
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
        let job = &mut store.jobs[index];
        job.state = JobState::Running;
        job.updated_at_ms = now_ms();
        activate(job);
        self.persist(&store)?;
        Ok(true)
    }

    pub fn list(&self) -> io::Result<Vec<JobRecord>> {
        let (_guard, store) = self.load()?;
        Ok(store.jobs.clone())
    }

    /// Claim a journaled workflow continuation before starting any guest code.
    /// `activate` only changes the durable snapshot. A failed publication releases
    /// the owner lease because this continuation is proven not to have started.
    pub(crate) fn claim_workflow(
        &self,
        id: &str,
        activate: impl FnOnce(&mut JobRecord) -> bool,
    ) -> io::Result<bool> {
        let (_guard, mut store) = self.load()?;
        let Some(job) = store.jobs.iter_mut().find(|job| job.id == id) else {
            return Ok(false);
        };
        if job.kind != "workflow"
            || !matches!(job.state, JobState::Queued | JobState::Waiting | JobState::Interrupted)
        {
            return Ok(false);
        }
        let mut owned = self.owned.lock().map_err(lock_error)?;
        let acquired = if owned.contains_key(id) {
            false
        } else {
            let owner = self.owner_file(id)?;
            match owner.try_lock() {
                Ok(()) => { owned.insert(id.to_owned(), owner); true }
                Err(TryLockError::WouldBlock) => return Ok(false),
                Err(TryLockError::Error(error)) => return Err(error),
            }
        };
        if !activate(job) {
            if acquired { owned.remove(id); }
            return Ok(false);
        }
        job.state = JobState::Running;
        job.updated_at_ms = now_ms();
        job.error = None;
        if let Err(error) = self.persist(&store) {
            owned.remove(id);
            return Err(error);
        }
        Ok(true)
    }

    /// Reconcile an abandoned claim through the existing owner-file lease. A
    /// visible Running record alone is not evidence that a guest was started.
    /// Live owners, including another registry in this process, are never taken
    /// over. The workflow engine must replay its saved journal before effects.
    pub(crate) fn recover_unowned_running(&self, id: &str) -> io::Result<Option<JobRecord>> {
        let (_guard, mut store) = self.load()?;
        let Some(job) = store.jobs.iter_mut().find(|job| job.id == id) else {
            return Ok(None);
        };
        if job.kind != "workflow" || job.state != JobState::Running {
            return Ok(None);
        }
        let mut owned = self.owned.lock().map_err(lock_error)?;
        if owned.contains_key(id) { return Ok(None); }
        let owner = self.owner_file(id)?;
        match owner.try_lock() {
            Ok(()) => (),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
        job.state = JobState::Interrupted;
        job.updated_at_ms = now_ms();
        job.error = Some("workflow claim has no active owner; recovering its saved journal".into());
        let result = job.clone();
        self.persist(&store)?;
        owned.insert(id.to_owned(), owner);
        Ok(Some(result))
    }

    /// Record external completion evidence without reopening the job or changing its terminal time.
    pub(crate) fn reconcile_metadata(
        &self,
        id: &str,
        reconcile: impl FnOnce(&mut serde_json::Value) -> bool,
    ) -> io::Result<()> {
        let (_guard, mut store) = self.load()?;
        if let Some(metadata) = store
            .jobs
            .iter_mut()
            .find(|job| job.id == id)
            .and_then(|job| job.metadata.as_mut())
            && reconcile(metadata)
        {
            self.persist(&store)?;
        }
        Ok(())
    }

    pub fn cancel(&self, id: &str) -> io::Result<Option<JobRecord>> {
        self.update_allow_interrupted(id, |job| {
            if !job.state.terminal() || job.state == JobState::Interrupted {
                job.state = JobState::Cancelling;
                job.status_message = Some("cancellation requested".into());
                // An explicit STOP takes precedence over a workflow that is
                // draining native children before publishing its own outcome.
                if let Some(metadata) = job
                    .metadata
                    .as_mut()
                    .and_then(serde_json::Value::as_object_mut)
                {
                    metadata.remove("native_finalization");
                }
            }
        })
    }

    pub fn update<F>(&self, id: &str, change: F) -> io::Result<Option<JobRecord>>
    where
        F: FnOnce(&mut JobRecord),
    {
        #[cfg(test)]
        if self.fail_next_update_load.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(io::Error::other("injected registry load failure"));
        }
        let (_guard, mut store) = self.load()?;
        let Some(job) = store.jobs.iter_mut().find(|job| job.id == id) else {
            return Ok(None);
        };
        if job.state.terminal() {
            return Ok(Some(job.clone()));
        }
        change(job);
        job.updated_at_ms = now_ms();
        let result = job.clone();
        self.persist(&store)?;
        if result.state.terminal() {
            self.owned.lock().map_err(lock_error)?.remove(id);
        }
        Ok(Some(result))
    }

    /// Serialize an effect's dispatch with STOP. The caller must durably record
    /// its intent first and release this lock before waiting for the effect.
    #[cfg(target_os = "linux")]
    pub(crate) fn while_running<T>(
        &self,
        id: &str,
        dispatch: impl FnOnce() -> T,
    ) -> io::Result<Option<T>> {
        let (_guard, store) = self.load()?;
        Ok(store
            .jobs
            .iter()
            .any(|job| job.id == id && job.state == JobState::Running)
            .then(dispatch))
    }

    /// Reopen a job whose owner process exited before it completed. Callers
    /// must have their own idempotent recovery protocol before using this.
    pub fn resume_interrupted(&self, id: &str) -> io::Result<Option<JobRecord>> {
        self.update_allow_interrupted(id, |job| {
            if job.state == JobState::Interrupted {
                job.state = JobState::Waiting;
                job.status_message = Some("job resumed after owner restart".into());
            }
        })
    }

    /// Reopen a terminal job only after its owning subsystem has validated a durable resume plan.
    pub(crate) fn reopen<F>(&self, id: &str, change: F) -> io::Result<Option<JobRecord>>
    where
        F: FnOnce(&mut JobRecord),
    {
        let (_guard, mut store) = self.load()?;
        let Some(job) = store.jobs.iter_mut().find(|job| job.id == id) else {
            return Ok(None);
        };
        change(job);
        job.updated_at_ms = now_ms();
        let result = job.clone();
        let mut acquired = false;
        if !result.state.terminal() {
            let mut owned = self.owned.lock().map_err(lock_error)?;
            if !owned.contains_key(id) {
                let owner = self.owner_file(id)?;
                match owner.try_lock() {
                    Ok(()) => {
                        owned.insert(id.to_owned(), owner);
                        acquired = true;
                    }
                    Err(TryLockError::WouldBlock) => {
                        return Err(io::Error::new(io::ErrorKind::WouldBlock, "job is owned"));
                    }
                    Err(TryLockError::Error(error)) => return Err(error),
                }
            }
        }
        if let Err(error) = self.persist(&store) {
            if acquired {
                self.owned.lock().map_err(lock_error)?.remove(id);
            }
            return Err(error);
        }
        Ok(Some(result))
    }

    fn update_allow_interrupted<F>(&self, id: &str, change: F) -> io::Result<Option<JobRecord>>
    where
        F: FnOnce(&mut JobRecord),
    {
        let (_guard, mut store) = self.load()?;
        let Some(job) = store.jobs.iter_mut().find(|job| job.id == id) else {
            return Ok(None);
        };
        if job.state.terminal() && job.state != JobState::Interrupted {
            return Ok(Some(job.clone()));
        }
        change(job);
        job.updated_at_ms = now_ms();
        let result = job.clone();
        self.persist(&store)?;
        Ok(Some(result))
    }

    #[cfg(test)]
    pub(crate) fn fail_next_update_load(&self) {
        self.fail_next_update_load.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn fail_next_directory_sync(&self) {
        self.fail_next_directory_sync
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn last_failed_publication(&self, id: &str) -> Option<JobRecord> {
        self.last_failed_publication.lock().unwrap().as_ref()?
            .jobs.iter().find(|job| job.id == id).cloned()
    }

    fn persist(&self, store: &Store) -> io::Result<()> {
        let bytes = serde_json::to_vec(store).map_err(invalid_store)?;
        // Opening can fail even when rename is permitted (e.g. mode 0300).
        // Establish that capability before publishing a different visible job.
        #[cfg(unix)]
        let parent = fs::File::open(self.path.parent().unwrap_or(Path::new(".")))?;
        let temporary = self.path.with_extension("tmp");
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()?;
        fs::rename(temporary, &self.path)?;
        #[cfg(test)]
        if self.fail_next_directory_sync.swap(false, std::sync::atomic::Ordering::SeqCst) {
            *self.last_failed_publication.lock().unwrap() = Some(store.clone());
            return Err(io::Error::other(UnconfirmedPublication(io::Error::other("injected directory sync failure"))));
        }
        // Persist the replacement directory entry as well as the file contents.
        // A saved workflow settlement must precede its guest continuation even
        // when the node, rather than only the owner process, loses power.
        #[cfg(unix)]
        parent.sync_all().map_err(|error| io::Error::other(UnconfirmedPublication(error)))?;
        Ok(())
    }
}

impl JobRegistry {
    pub async fn call(
        &self,
        identity: &ConnectionIdentity,
        request: catalog::Request,
    ) -> Option<CallToolResult> {
        if !matches!(identity.caller(), Caller::Principal(_)) {
            return Some(CallToolResult::structured_error(
                serde_json::json!({"code":"unauthorized","effect":"none"}),
            ));
        }
        let result = match request {
            catalog::Request::JobList(input) => self.list().map(|mut jobs| {
                if let Some(limit) = input.limit {
                    jobs.truncate(limit as usize);
                }
                serde_json::json!({"jobs":jobs})
            }),
            catalog::Request::JobGet(input) => self
                .get(&input.job_id)
                .map(|job| serde_json::json!({"job":job})),
            catalog::Request::JobCancel(input) => self
                .cancel(&input.job_id)
                .map(|job| serde_json::json!({"job":job})),
            _ => return None,
        };
        Some(match result {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::structured_error(
                serde_json::json!({"code":"job_store_unavailable",
                    "effect": if publication_unconfirmed(&error) { "unknown" } else { "none" }}),
            ),
        })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn hex_digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn invalid_store(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn lock_error<T>(_: std::sync::PoisonError<T>) -> io::Error {
    io::Error::other("job registry unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_client_observes_running_job() {
        let root = std::env::temp_dir().join(format!("herder-jobs-peer-{}", std::process::id()));
        let path = root.join("jobs.json");
        let owner = JobRegistry::open(&path).unwrap();
        let job = owner.start("session-convert", "peer-read", None).unwrap();
        owner
            .update(&job.id, |job| job.state = JobState::Running)
            .unwrap();
        let peer = JobRegistry::open(path).unwrap();
        let observed = peer.get(&job.id).unwrap().unwrap().state;
        fs::remove_dir_all(root).unwrap();
        assert_eq!(observed, JobState::Running);
    }

    #[test]
    fn restart_marks_non_terminal_job_interrupted_and_keeps_terminal_receipt() {
        let root = std::env::temp_dir().join(format!("herder-jobs-{}", now_ms()));
        let path = root.join("jobs.json");
        let registry = JobRegistry::open(&path).unwrap();
        let job = registry
            .start("session-convert", "same-key", Some("session".into()))
            .unwrap();
        registry
            .update(&job.id, |job| {
                job.state = JobState::Completed;
                job.progress = 100;
                job.result = Some(serde_json::json!({"complete": true}));
            })
            .unwrap();
        let pending = registry.start("browser-wake", "pending", None).unwrap();
        drop(registry);
        let reopened = JobRegistry::open(&path).unwrap();
        assert_eq!(
            reopened
                .start("session-convert", "same-key", None)
                .unwrap()
                .state,
            JobState::Completed
        );
        assert_eq!(
            reopened.get(&pending.id).unwrap().unwrap().state,
            JobState::Interrupted
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restart_does_not_make_a_cancel_requested_job_resumable() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("jobs.json");
        let registry = JobRegistry::open(&path).unwrap();
        let job = registry
            .start("workflow", "stop-before-restart", None)
            .unwrap();
        assert_eq!(
            registry.cancel(&job.id).unwrap().unwrap().state,
            JobState::Cancelling
        );
        drop(registry);

        let registry = JobRegistry::open(&path).unwrap();
        assert_eq!(
            registry.get(&job.id).unwrap().unwrap().state,
            JobState::Cancelling
        );
        assert_eq!(
            registry.resume_interrupted(&job.id).unwrap().unwrap().state,
            JobState::Cancelling
        );
    }

    #[test]
    fn interrupted_job_can_be_reopened_without_reopening_other_terminal_states() {
        let root = std::env::temp_dir().join(format!("herder-jobs-resume-{}", now_ms()));
        let path = root.join("jobs.json");
        let registry = JobRegistry::open(&path).unwrap();
        let job = registry.start("workflow", "resume", None).unwrap();
        drop(registry);
        let registry = JobRegistry::open(&path).unwrap();
        assert_eq!(
            registry.resume_interrupted(&job.id).unwrap().unwrap().state,
            JobState::Waiting
        );
        registry
            .update(&job.id, |job| job.state = JobState::Completed)
            .unwrap();
        assert_eq!(
            registry.resume_interrupted(&job.id).unwrap().unwrap().state,
            JobState::Completed
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_exec_durable_cancellation_requires_process_receipt_after_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("jobs.json");
        let registry = JobRegistry::open(&path).unwrap();
        let job = registry.start("workflow", "native-stop", None).unwrap();
        registry.cancel(&job.id).unwrap();
        drop(registry);
        let reopened = JobRegistry::open_with_queued(&path, |job| job.kind == "workflow").unwrap();
        assert_eq!(
            reopened.get(&job.id).unwrap().unwrap().state,
            JobState::Cancelling,
            "a durable process supervisor must confirm tree completion before cancellation is terminal"
        );
    }

    #[test]
    fn native_exec_terminal_intent_survives_restart_but_explicit_cancel_wins() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("jobs.json");
        let registry = JobRegistry::open(&path).unwrap();
        let job = registry
            .start("workflow", "native-finishing", None)
            .unwrap();
        registry
            .update(&job.id, |job| {
                job.state = JobState::Cancelling;
                job.metadata = Some(serde_json::json!({"native_exec_protocol":1,
                "native_finalization":{"state":"completed","result":"winner"}}));
            })
            .unwrap();
        drop(registry);
        let registry = JobRegistry::open_with_queued(&path, |job| {
            job.metadata
                .as_ref()
                .is_some_and(|metadata| metadata["native_exec_protocol"] == 1)
        })
        .unwrap();
        let saved = registry.get(&job.id).unwrap().unwrap();
        assert_eq!(saved.state, JobState::Cancelling);
        assert_eq!(
            saved.metadata.as_ref().unwrap()["native_finalization"]["result"],
            "winner"
        );
        let stopped = registry.cancel(&job.id).unwrap().unwrap();
        assert_eq!(stopped.state, JobState::Cancelling);
        assert!(
            stopped
                .metadata
                .as_ref()
                .unwrap()
                .get("native_finalization")
                .is_none(),
            "an explicit STOP must override automatic finalization's result"
        );
    }

    #[test]
    fn reopened_job_reacquires_its_owner_lock() {
        let root = std::env::temp_dir().join(format!("herder-jobs-reopen-lock-{}", now_ms()));
        let path = root.join("jobs.json");
        let registry = JobRegistry::open(&path).unwrap();
        let job = registry.start("workflow", "resume-lock", None).unwrap();
        registry
            .update(&job.id, |job| job.state = JobState::Failed)
            .unwrap();
        registry
            .reopen(&job.id, |job| job.state = JobState::Waiting)
            .unwrap();
        let observer = JobRegistry::open(&path).unwrap();
        assert_eq!(
            observer.get(&job.id).unwrap().unwrap().state,
            JobState::Waiting
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reopen_releases_a_new_owner_lock_when_persist_fails() {
        let root = std::env::temp_dir().join(format!("herder-jobs-reopen-error-{}", now_ms()));
        let path = root.join("jobs.json");
        let registry = JobRegistry::open(&path).unwrap();
        let job = registry.start("workflow", "resume-error", None).unwrap();
        registry
            .update(&job.id, |job| job.state = JobState::Failed)
            .unwrap();
        fs::create_dir(path.with_extension("tmp")).unwrap();
        assert!(
            registry
                .reopen(&job.id, |job| job.state = JobState::Waiting)
                .is_err()
        );
        fs::remove_dir(path.with_extension("tmp")).unwrap();
        let observer = JobRegistry::open(&path).unwrap();
        observer
            .reopen(&job.id, |job| job.state = JobState::Waiting)
            .unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn review_stop_post_rename_sync_failure_reports_unknown_effect() {
        let directory = tempfile::tempdir().unwrap();
        let registry = JobRegistry::open(directory.path().join("jobs.json")).unwrap();
        let job = registry.start("workflow", "stop-publication-failure", None).unwrap();
        registry.fail_next_directory_sync();
        let error = registry.cancel(&job.id).unwrap_err();
        assert!(publication_unconfirmed(&error));
        assert_eq!(registry.get(&job.id).unwrap().unwrap().state, JobState::Cancelling);
    }

    #[test]
    fn native_job_publication_opens_directory_before_rename() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 { return; }
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jobs.json");
        let registry = JobRegistry::open(&path).unwrap();
        registry.start("workflow", "existing", None).unwrap();
        let before = fs::read(&path).unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o300)).unwrap();
        let failed = registry.start("workflow", "not-published", None);
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(failed.is_err());
        assert_eq!(fs::read(path).unwrap(),before, "a directory-open failure must not publish Queued work");
    }
}
