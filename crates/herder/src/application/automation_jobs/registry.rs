use super::{archive::{self, Archivable}, helpers::{hex_digest, invalid_store, lock_error, now_ms}, store_cache::{self, Shared}, types::{JobRecord, JobState, Store, UnconfirmedPublication}};
use std::{collections::HashMap, fs::{self, File, OpenOptions, TryLockError}, io::{self, Write}, path::{Path, PathBuf}, sync::{Arc, Mutex}};

use super::runs;

pub(super) struct Publication {
    pub archived: bool,
    records: Vec<File>,
}

pub struct JobRegistry {
    #[cfg(test)]
    pub(crate) loads: std::sync::atomic::AtomicUsize,
    pub(super) path: PathBuf,
    /// What this process knows of the files at `path`.
    pub(super) shared: Arc<Shared>,
    pub(super) owned: Mutex<HashMap<String, File>>,
    archivable: Archivable,
    #[cfg(test)]
    pub(super) fail_next_directory_sync: std::sync::atomic::AtomicBool,
    /// Runs where this registry waits for the disk.
    #[cfg(test)]
    pub(super) on_sync: Mutex<Option<Box<dyn Fn() + Send>>>,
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
        let path = path.into();
        let registry = Self {
            #[cfg(test)]
            loads: Default::default(),
            shared: store_cache::shared(&path),
            path,
            owned: Mutex::default(),
            archivable,
            #[cfg(test)]
            fail_next_directory_sync: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            on_sync: Mutex::default(),
            #[cfg(test)]
            fail_next_update_load: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            last_failed_publication: Mutex::new(None),
        };
        fs::create_dir_all(registry.path.parent().unwrap_or(Path::new(".")))?;
        let (guard, mut store) = registry.load()?;
        if runs::workflow(&registry.path) {
            registry.disk_index()?.sweep(&registry.path)?;
        }
        let mut changed = runs::workflow(&registry.path) && !store.jobs.is_empty()
            && registry.shared.store.lock().map_err(lock_error)?.index.is_none();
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
                    let job = Arc::make_mut(job);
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
            registry.persist(guard, &store, true)?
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

    fn disk_index(&self) -> io::Result<runs::Index> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
            Err(e) => return Err(e),
        };
        serde_json::from_slice(&bytes).or_else(|_| {
            serde_json::from_slice::<Store>(&bytes).map(|_| runs::Index::default())
        }).map_err(invalid_store)
    }

    pub(super) fn load(&self) -> io::Result<(File, Store)> {
        #[cfg(test)]
        self.loads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let guard = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))?;
        guard.lock()?;
        let store = self.shared.store.lock().map_err(lock_error)?.read(&self.path)?;
        Ok((guard, store))
    }

    #[cfg(test)]
    pub(super) fn read_store(path: &Path) -> io::Result<Store> {
        store_cache::StoreCache::default().read(path)
    }

    pub(crate) fn read_job(path: &Path, id: &str) -> io::Result<Option<JobRecord>> {
        // Keep referenced records alive until the routing lookup finishes.
        let _guard = if runs::workflow(path) && path.parent().is_some_and(Path::is_dir) {
            let guard = OpenOptions::new().read(true).write(true).create(true).truncate(false)
                .open(path.with_extension("lock"))?;
            guard.lock_shared()?;
            Some(guard)
        } else { None };
        let shared = store_cache::shared(path);
        let store = shared.store.lock().map_err(lock_error)?.read(path)?;
        match store.jobs.into_iter().find(|job| job.id == id) {
            Some(job) => Ok(Some(Arc::unwrap_or_clone(job))),
            None => shared.archived.lock().map_err(lock_error)?.find(path, id),
        }
    }

    pub(super) fn archived(&self, id: &str) -> io::Result<Option<JobRecord>> {
        self.shared.archived.lock().map_err(lock_error)?.find(&self.path, id)
    }

    /// The live store, with job `id` back in it when it was archived. The job
    /// really returns only if the caller persists the store.
    pub(super) fn load_job(&self, id: &str) -> io::Result<(File, Store)> {
        let (guard, mut store) = self.load()?;
        if !store.jobs.iter().any(|job| job.id == id) {
            store.jobs.extend(self.archived(id)?.map(Arc::new));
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
        let (guard, mut store) = self.load()?;
        if let Some(existing) = store
            .jobs
            .iter()
            .find(|job| job.kind == kind && job.request_key == request_key)
        {
            return Ok((JobRecord::clone(existing), false));
        }
        let id = job_id(&kind, &request_key)?;
        if let Some(existing) = self.archived(&id)? {
            return Ok((existing, false));
        }
        if store.jobs.iter().any(|job| conflicts(job)) {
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
        store.jobs.push(Arc::new(job.clone()));
        let publication = self.publish(&store)?;
        self.owned.lock().map_err(lock_error)?.insert(job.id.clone(), owner);
        drop(guard);
        self.reach_disk(publication).inspect_err(|_| self.release_unconfirmed_claim(&job.id))?;
        Ok((job, true))
    }


    /// Publish the store under its lock, then let the lock go before waiting
    /// for the disk: a saturated one holds a sync for minutes, and every other
    /// reader and writer of jobs needs the lock.
    pub(super) fn persist(&self, guard: File, store: &Store, wait: bool) -> io::Result<()> {
        let publication = self.publish(store)?;
        drop(guard);
        if wait || publication.archived { self.reach_disk(publication) } else { Ok(()) }
    }

    /// Replace the visible store and return the files that need a durability barrier.
    /// The caller holds the store lock. A crash of the process loses nothing.
    pub(super) fn publish(&self, store: &Store) -> io::Result<Publication> {
        // A history that cannot be written must not stop live jobs: they stay together.
        let live = archive::split(&store.jobs, now_ms(), self.archivable).and_then(|(live, finished)| {
            archive::append(&self.path, &finished)
                .inspect_err(|error| crate::application::log_queue::line(format!("job history not archived, kept in the live store: {error}")))
                .ok()
                .map(|()| Store { jobs: live })
        });
        let visible = live.as_ref().unwrap_or(store);
        // Opening can fail even when rename is permitted (e.g. mode 0300).
        // Establish that capability before publishing a different visible job.
        #[cfg(unix)]
        drop(self.directory()?);
        let temporary = self.path.with_extension("tmp");
        let mut file = File::create(&temporary)?;
        let mut cache = self.shared.store.lock().map_err(lock_error)?;
        let mut records = Vec::new();
        let index = runs::workflow(&self.path).then(|| {
            runs::Index::stage(&self.path, visible, cache.previous(), &mut records)
        }).transpose()?;
        let bytes = match &index {
            Some(index) => serde_json::to_vec(index),
            None => serde_json::to_vec(visible),
        }.map_err(invalid_store)?;
        file.write_all(&bytes)?;
        fs::rename(temporary, &self.path)?;
        if let Some(next) = &index {
            super::workflow_changes::published(cache.index.as_ref(), next);
        }
        if let (Some(old), Some(next)) = (cache.index.take(), index.as_ref()) {
            next.supersede(&self.path, &old, &mut cache.pending);
        }
        cache.index = index;
        cache.keep(file, visible);
        Ok(Publication { archived: live.is_some(), records })
    }

    #[cfg(unix)]
    fn directory(&self) -> io::Result<File> {
        File::open(self.path.parent().unwrap_or(Path::new(".")))
    }

    /// Wait until the visible store is on the disk. A saved workflow settlement
    /// must precede its guest continuation even when the node, rather than only
    /// the owner process, loses power. A newer store, published by somebody
    /// else meanwhile, holds this change too. If it replaces the file between the
    /// two syncs, the filesystem keeps its data ahead of its name: ext4 writes a
    /// file out before it commits the rename over another one (`auto_da_alloc`,
    /// `data=ordered`). Never under the store lock.
    pub(super) fn reach_disk(&self, publication: Publication) -> io::Result<()> {
        let pending = self.shared.store.lock().map_err(lock_error)?.pending.clone();
        let sync = || {
            #[cfg(test)]
            if let Some(sync) = self.on_sync.lock().unwrap().as_ref() { sync() }
            #[cfg(test)]
            if self.fail_next_directory_sync.swap(false, std::sync::atomic::Ordering::SeqCst) {
                *self.last_failed_publication.lock().unwrap() = Some(Self::read_store(&self.path)?);
                return Err(io::Error::other("injected directory sync failure"));
            }
            if publication.archived { File::open(archive::path(&self.path))?.sync_all()?; }
            for file in &publication.records { file.sync_all()?; }
            File::open(&self.path)?.sync_all()?;
            #[cfg(unix)]
            self.directory()?.sync_all()?;
            Ok(())
        };
        crate::store::durability::aside(sync)
            .map_err(|error| io::Error::other(UnconfirmedPublication(error)))?;
        if !pending.is_empty() {
            // A later publisher may have restored a digest while sync waited.
            let cleanup = || -> io::Result<()> {
                let guard = File::options().read(true).write(true).open(self.path.with_extension("lock"))?;
                guard.lock()?;
                let current = self.disk_index()?;
                current.retire(&self.path, &pending, &mut self.shared.store.lock().map_err(lock_error)?.pending);
                Ok(())
            };
            if let Err(error) = cleanup() {
                crate::application::log_queue::line(format!("workflow cleanup deferred: {error}"));
            }
        }
        Ok(())
    }
}
