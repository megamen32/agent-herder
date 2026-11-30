//! Durable, cooperative background jobs for the native owner runtime.
//!
//! The registry is deliberately small. It persists ownership and terminal
//! evidence, turns an interrupted non-terminal job into `interrupted` on the
//! next open, and never replays work whose admission is ambiguous.

use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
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
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Store {
    jobs: Vec<JobRecord>,
}

pub struct JobRegistry {
    path: PathBuf,
    store: Mutex<Store>,
}

impl JobRegistry {
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let mut store = if path.exists() {
            let bytes = fs::read(&path)?;
            serde_json::from_slice::<Store>(&bytes).map_err(invalid_store)?
        } else {
            Store::default()
        };
        let now = now_ms();
        for job in &mut store.jobs {
            if matches!(
                job.state,
                JobState::Queued | JobState::Running | JobState::Waiting | JobState::Cancelling
            ) {
                job.state = JobState::Interrupted;
                job.updated_at_ms = now;
                job.error = Some("owner restarted before job completion".into());
            }
        }
        let registry = Self {
            path,
            store: Mutex::new(store),
        };
        registry.persist()?;
        Ok(registry)
    }

    pub fn start(
        &self,
        kind: impl Into<String>,
        request_key: impl Into<String>,
        owner_session_id: Option<String>,
    ) -> io::Result<JobRecord> {
        let kind = kind.into();
        let request_key = request_key.into();
        if kind.is_empty() || kind.len() > 128 || request_key.is_empty() || request_key.len() > 256
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid job identity",
            ));
        }
        let mut store = self.store.lock().map_err(lock_error)?;
        if let Some(existing) = store
            .jobs
            .iter()
            .find(|job| job.kind == kind && job.request_key == request_key)
        {
            return Ok(existing.clone());
        }
        let now = now_ms();
        let job = JobRecord {
            id: format!(
                "job-{now:016x}-{:08x}-{:x}",
                stable_id(&kind, &request_key),
                store.jobs.len()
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
            error: None,
        };
        store.jobs.push(job.clone());
        drop(store);
        self.persist()?;
        Ok(job)
    }

    pub fn get(&self, id: &str) -> io::Result<Option<JobRecord>> {
        let store = self.store.lock().map_err(lock_error)?;
        Ok(store.jobs.iter().find(|job| job.id == id).cloned())
    }

    pub fn list(&self) -> io::Result<Vec<JobRecord>> {
        let store = self.store.lock().map_err(lock_error)?;
        Ok(store.jobs.clone())
    }

    pub fn cancel(&self, id: &str) -> io::Result<Option<JobRecord>> {
        self.update(id, |job| {
            if !job.state.terminal() {
                job.state = JobState::Cancelling;
                job.status_message = Some("cancellation requested".into());
            }
        })
    }

    pub fn update<F>(&self, id: &str, change: F) -> io::Result<Option<JobRecord>>
    where
        F: FnOnce(&mut JobRecord),
    {
        let mut store = self.store.lock().map_err(lock_error)?;
        let Some(job) = store.jobs.iter_mut().find(|job| job.id == id) else {
            return Ok(None);
        };
        change(job);
        job.updated_at_ms = now_ms();
        let result = job.clone();
        drop(store);
        self.persist()?;
        Ok(Some(result))
    }

    fn persist(&self) -> io::Result<()> {
        let bytes = {
            let store = self.store.lock().map_err(lock_error)?;
            serde_json::to_vec_pretty(&*store).map_err(invalid_store)?
        };
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let temporary = self.path.with_extension("tmp");
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()?;
        fs::rename(temporary, &self.path)
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn stable_id(kind: &str, request_key: &str) -> u32 {
    kind.bytes()
        .chain([0])
        .chain(request_key.bytes())
        .fold(2166136261, |hash, byte| hash ^ u32::from(byte))
        .wrapping_mul(16777619)
}

fn invalid_store(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn lock_error<T>(_: std::sync::PoisonError<T>) -> io::Error {
    io::Error::new(io::ErrorKind::Other, "job registry unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
