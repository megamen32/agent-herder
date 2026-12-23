use super::{archive::{self, Archivable}, helpers::{hex_digest, invalid_store, lock_error, now_ms}, types::{JobRecord, JobState, Store, UnconfirmedPublication}};
use std::{collections::HashMap, fs::{self, File, OpenOptions, TryLockError}, io, path::{Path, PathBuf}, sync::Mutex};

pub struct JobRegistry {
    pub(super) path: PathBuf,
    pub(super) owned: Mutex<HashMap<String, File>>,
    archivable: Archivable,
    archived: Mutex<archive::Index>,
    #[cfg(test)]
    pub(super) fail_next_directory_sync: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    pub(super) fail_next_update_load: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    pub(super) last_failed_publication: Mutex<Option<Store>>,
}

/// The same work has the same job, wherever its record is kept.
pub(super) fn job_id(kind: &str, request_key: &str) -> io::Result<String> {
    let identity = serde_json::to_vec(&(kind, request_key)).map_err(invalid_store)?;
    Ok(format!("job-{}", hex_digest(&identity)))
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
        Self::open_with_history(path, durable_queue, |_| false)
    }

    /// Finished jobs that `archivable` accepts move out of the live store.
    pub(crate) fn open_with_history(
        path: impl Into<PathBuf>,
        durable_queue: impl Fn(&JobRecord) -> bool,
        archivable: Archivable,
    ) -> io::Result<Self> {
        let registry = Self {
            path: path.into(),
            owned: Mutex::default(),
            archivable,
            archived: Mutex::default(),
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
            match crate::application::lock_blip::try_lock_within(&owner, std::time::Duration::from_millis(250)) {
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

    pub(super) fn owner_file(&self, id: &str) -> io::Result<File> {
        let suffix = hex_digest(id.as_bytes());
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension(format!("owner-{suffix}")))
    }

    pub(super) fn load(&self) -> io::Result<(File, Store)> {
        let guard = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))?;
        guard.lock()?;
        Ok((guard, Self::read_store(&self.path)?))
    }

    pub(super) fn read_store(path: &Path) -> io::Result<Store> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(invalid_store),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Store::default()),
            Err(e) => Err(e),
        }
    }

    pub(crate) fn read_job(path: &Path, id: &str) -> io::Result<Option<JobRecord>> {
        // Writers replace the whole file atomically, so routing needs no write lock.
        // A job leaves this file only after its archived line is complete.
        match Self::read_store(path)?.jobs.into_iter().find(|job| job.id == id) {
            Some(job) => Ok(Some(job)),
            None => archive::Index::default().find(path, id),
        }
    }

    pub(super) fn archived(&self, id: &str) -> io::Result<Option<JobRecord>> {
        self.archived.lock().map_err(lock_error)?.find(&self.path, id)
    }

    /// The live store, with job `id` back in it when it was archived. The job
    /// really returns only if the caller persists the store.
    pub(super) fn load_job(&self, id: &str) -> io::Result<(File, Store)> {
        let (guard, mut store) = self.load()?;
        if !store.jobs.iter().any(|job| job.id == id) {
            store.jobs.extend(self.archived(id)?);
        }
        Ok((guard, store))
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
        let id = job_id(&kind, &request_key)?;
        if let Some(existing) = self.archived(&id)? {
            return Ok((existing, false));
        }
        if store.jobs.iter().any(conflicts) {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        let now = now_ms();
        let job = JobRecord {
            id,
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
        crate::application::lock_blip::try_lock(&owner).map_err(io::Error::from)?;
        store.jobs.push(job.clone());
        self.persist(&store)?;
        self.owned
            .lock()
            .map_err(lock_error)?
            .insert(job.id.clone(), owner);
        Ok((job, true))
    }


    pub(super) fn persist(&self, store: &Store) -> io::Result<()> {
        // A history that cannot be written must not stop live jobs: they stay together.
        let live = archive::split(&store.jobs, now_ms(), self.archivable).and_then(|(live, finished)| {
            archive::append(&self.path, &finished)
                .inspect_err(|error| crate::application::log_queue::line(format!("job history not archived, kept in the live store: {error}")))
                .ok()
                .map(|()| Store { jobs: live })
        });
        let store = live.as_ref().unwrap_or(store);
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
