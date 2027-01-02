use super::{archive::{self, Newest}, registry::{JobRegistry, job_id}, types::{JobRecord, JobState}, helpers::{lock_error, must_reach_disk, now_ms}};
use std::{fs::TryLockError, io, sync::Arc};

/// The jobs that `keep` accepts, as records of their own.
fn owned(jobs: Vec<Arc<JobRecord>>, keep: impl Fn(&JobRecord) -> bool) -> Vec<JobRecord> {
    jobs.into_iter().filter(|job| keep(job)).map(Arc::unwrap_or_clone).collect()
}

impl JobRegistry {
    /// Release a continuation lease only after its task has stopped. A later
    /// tick may then reconcile the visible journal rather than leave Running
    /// pinned to an owner whose checkpoint write failed.
    pub(crate) fn release_unconfirmed_claim(&self, id: &str) {
        if let Ok(mut owned) = self.owned.lock() {
            owned.remove(id);
        }
    }

    pub fn get(&self, id: &str) -> io::Result<Option<JobRecord>> {
        let (_guard, store) = self.load_job(id)?;
        Ok(store.jobs.iter().find(|job| job.id == id).map(|job| JobRecord::clone(job)))
    }

    /// The hand-out may observe a terminal run while checking its exact task
    /// claim. Reopening this same ID must acquire the existing per-run owner
    /// lease, so keep that lease (not the job-store lock) through the caller's
    /// task transaction. Unknown, changed, or owned jobs are not recoverable.
    pub(crate) fn observe_terminal_for_recovery(&self, id: &str) -> io::Result<Option<(JobRecord, std::fs::File)>> {
        let eligible = |job: &JobRecord| job.kind == "workflow"
            && matches!(job.state, JobState::Completed | JobState::Failed | JobState::Cancelled);
        let Some(before) = self.get(id)?.filter(eligible) else { return Ok(None) };
        let owned = self.owned.lock().map_err(lock_error)?;
        if owned.contains_key(id) { return Ok(None); }
        let owner = self.owner_file(id)?;
        match owner.try_lock() {
            Ok(()) => (),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
        // Never hold the ownership-map mutex while loading the job store.
        // Another reopen cannot acquire this independently opened owner file.
        drop(owned);
        let Some(current) = self.get(id)?.filter(eligible) else { return Ok(None) };
        if current != before { return Ok(None); }
        Ok(Some((current, owner)))
    }

    /// Check peer jobs and claim an effect-free queued job in one transaction.
    pub(crate) fn claim_queued(
        &self,
        id: &str,
        conflicts: impl Fn(&JobRecord) -> bool,
        activate: impl FnOnce(&mut JobRecord),
    ) -> io::Result<bool> {
        let (guard, mut store) = self.load()?;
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
        drop(owned);
        let job = Arc::make_mut(&mut store.jobs[index]);
        job.state = JobState::Running;
        job.updated_at_ms = now_ms();
        activate(job);
        self.persist(guard, &store, true)?;
        Ok(true)
    }

    /// Every job that can still change, and the recently finished ones.
    pub(crate) fn live(&self) -> io::Result<Vec<Arc<JobRecord>>> {
        let (_guard, store) = self.load()?;
        Ok(store.jobs)
    }

    /// The append-only file of finished jobs. It only grows: read it from a saved offset.
    pub(crate) fn history_path(&self) -> std::path::PathBuf {
        archive::path(&self.path)
    }

    pub(crate) fn find(&self, kind: &str, request_key: &str) -> io::Result<Option<JobRecord>> {
        self.get(&job_id(kind, request_key)?)
    }

    /// All jobs ever admitted, the whole history at once: the measure for the
    /// bounded reads below, and only for tests.
    #[cfg(test)]
    pub(crate) fn list(&self) -> io::Result<Vec<JobRecord>> {
        let live = owned(self.live()?, |_| true);
        Ok(archive::merge(archive::read_all(&self.path)?, live))
    }

    /// Jobs whose request key is `wanted`, finished ones included, as `list`
    /// orders them. Reads only their records, so a tick may ask for it.
    pub(crate) fn list_keyed(&self, wanted: impl Fn(&str) -> bool) -> io::Result<Vec<JobRecord>> {
        let live = owned(self.live()?, |job| wanted(&job.request_key));
        let archived = self.shared.archived.lock().map_err(lock_error)?.keyed(&self.path, wanted)?;
        Ok(archive::merge(archived, live))
    }

    /// The newest `limit` jobs that `keep` accepts, finished ones included,
    /// newest first. Holds no other record of the history in memory.
    pub(crate) fn newest(&self, by: Newest, limit: usize, keep: impl Fn(&JobRecord) -> bool) -> io::Result<Vec<JobRecord>> {
        self.newest_in_time(by, limit, |_, _| true, true, Default::default(), keep).map(|jobs| {
            jobs.into_iter().map(|job| Arc::unwrap_or_clone(job)).collect()
        })
    }

    /// Check time bounds against the history index before reading any run bodies.
    pub(crate) fn newest_in_time(
        &self,
        by: Newest,
        limit: usize,
        time_matches: impl Fn(u64, u64) -> bool,
        history: bool,
        listed: super::archive::Listed<'_>,
        keep: impl Fn(&JobRecord) -> bool,
    ) -> io::Result<Vec<Arc<JobRecord>>> {
        let jobs = self.live()?;
        let live = jobs.iter().map(|job| job.id.as_str()).collect();
        let places = if history {
            self.shared.archived.lock().map_err(lock_error)?.newest(&self.path, by, &live, &time_matches, listed)?
        } else {
            None
        };
        let mut jobs: Vec<_> = jobs.into_iter()
            .filter(|job| time_matches(job.created_at_ms, job.updated_at_ms) && keep(job))
            .collect();
        if let Some(places) = places {
            jobs.extend(places.read(limit, keep)?.into_iter().map(Arc::new));
        }
        jobs.sort_by_key(|job| std::cmp::Reverse(by.of(job.created_at_ms, job.updated_at_ms)));
        jobs.truncate(limit);
        Ok(jobs)
    }

    /// Claim a journaled workflow continuation before starting any guest code.
    /// `activate` only changes the durable snapshot. A failed publication releases
    /// the owner lease because this continuation is proven not to have started.
    pub(crate) fn claim_workflow(
        &self,
        id: &str,
        activate: impl FnOnce(&mut JobRecord) -> bool,
    ) -> io::Result<bool> {
        let (guard, mut store) = self.load()?;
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
        let job = Arc::make_mut(job);
        if !activate(job) {
            if acquired { owned.remove(id); }
            return Ok(false);
        }
        drop(owned);
        job.state = JobState::Running;
        job.updated_at_ms = now_ms();
        job.error = None;
        if let Err(error) = self.persist(guard, &store, true) {
            self.release_unconfirmed_claim(id);
            return Err(error);
        }
        Ok(true)
    }

    /// Reconcile an abandoned claim through the existing owner-file lease. A
    /// visible Running record alone is not evidence that a guest was started.
    /// Live owners, including another registry in this process, are never taken
    /// over. The workflow engine must replay its saved journal before effects.
    pub(crate) fn recover_unowned_running(&self, id: &str) -> io::Result<Option<JobRecord>> {
        let (guard, mut store) = self.load()?;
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
        let job = Arc::make_mut(job);
        job.state = JobState::Interrupted;
        job.updated_at_ms = now_ms();
        job.error = Some("workflow claim has no active owner; recovering its saved journal".into());
        let result = job.clone();
        let publication = self.publish(&store)?;
        owned.insert(id.to_owned(), owner);
        drop((owned, guard));
        self.reach_disk(publication).inspect_err(|_| self.release_unconfirmed_claim(id))?;
        Ok(Some(result))
    }

    /// Record external completion evidence without reopening the job or changing its terminal time.
    pub(crate) fn reconcile_metadata(
        &self,
        id: &str,
        reconcile: impl FnOnce(&mut serde_json::Value) -> bool,
    ) -> io::Result<()> {
        let (guard, mut store) = self.load_job(id)?;
        if let Some(metadata) = store
            .jobs
            .iter_mut()
            .find(|job| job.id == id)
            .and_then(|job| Arc::make_mut(job).metadata.as_mut())
            && reconcile(metadata)
        {
            self.persist(guard, &store, true)?;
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
        self.update_shared(id, |job| change(Arc::make_mut(job)))
            .map(|saved| saved.map(Arc::unwrap_or_clone))
    }

    /// Keep observation and mutation under the same lock; copy only on mutation.
    pub(crate) fn update_shared(
        &self,
        id: &str,
        change: impl FnOnce(&mut Arc<JobRecord>),
    ) -> io::Result<Option<Arc<JobRecord>>>
    {
        #[cfg(test)]
        if self.fail_next_update_load.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(io::Error::other("injected registry load failure"));
        }
        let (guard, mut store) = self.load_job(id)?;
        let Some(job) = store.jobs.iter_mut().find(|job| job.id == id) else {
            return Ok(None);
        };
        if job.state.terminal() {
            return Ok(Some(Arc::clone(job)));
        }
        let before = Arc::clone(job);
        change(job);
        // A tick may confirm the same facts for hours; the store is written whole.
        if Arc::ptr_eq(job, &before) || **job == *before {
            return Ok(Some(before));
        }
        Arc::make_mut(job).updated_at_ms = now_ms();
        let result = Arc::clone(job);
        let publication = self.publish(&store)?;
        // Whoever reopens the finished job next must find its lease free.
        if result.state.terminal() {
            self.release_unconfirmed_claim(id);
        }
        drop(guard);
        if publication.archived || must_reach_disk(&before, &result) {
            self.reach_disk(publication)?;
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
                if job.kind == "workflow"
                    && let Some(metadata) = job.metadata.as_mut().and_then(serde_json::Value::as_object_mut)
                {
                    let key = super::WORKFLOW_OWNER_RECOVERY;
                    let epoch = metadata.get(key).and_then(serde_json::Value::as_u64)
                        .map_or(job.updated_at_ms, |prior| job.updated_at_ms.max(prior.saturating_add(1)));
                    metadata.insert(key.into(), epoch.into());
                }
                job.state = JobState::Waiting;
                job.status_message = Some("job resumed after owner restart".into());
                job.error = None;
            }
        })
    }

    /// Reopen a terminal job only after its owning subsystem has validated a durable resume plan.
    pub(crate) fn reopen<F>(&self, id: &str, change: F) -> io::Result<Option<JobRecord>>
    where
        F: FnOnce(&mut JobRecord),
    {
        let (guard, mut store) = self.load_job(id)?;
        let Some(job) = store.jobs.iter_mut().find(|job| job.id == id) else {
            return Ok(None);
        };
        let job = Arc::make_mut(job);
        change(job);
        job.updated_at_ms = now_ms();
        let result = job.clone();
        let mut acquired = false;
        if !result.state.terminal() {
            let mut owned = self.owned.lock().map_err(lock_error)?;
            if !owned.contains_key(id) {
                let owner = self.owner_file(id)?;
                match crate::application::lock_blip::try_lock(&owner) {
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
        if let Err(error) = self.persist(guard, &store, true) {
            if acquired {
                self.owned.lock().map_err(lock_error)?.remove(id);
            }
            return Err(error);
        }
        Ok(Some(result))
    }

    pub(super) fn update_allow_interrupted<F>(&self, id: &str, change: F) -> io::Result<Option<JobRecord>>
    where
        F: FnOnce(&mut JobRecord),
    {
        let (guard, mut store) = self.load_job(id)?;
        let Some(job) = store.jobs.iter_mut().find(|job| job.id == id) else {
            return Ok(None);
        };
        if job.state.terminal() && job.state != JobState::Interrupted {
            return Ok(Some(JobRecord::clone(job)));
        }
        let before = Arc::clone(job);
        let job = Arc::make_mut(job);
        change(job);
        job.updated_at_ms = now_ms();
        let result = job.clone();
        self.persist(guard, &store, must_reach_disk(&before, &result))?;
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
            .jobs.iter().find(|job| job.id == id).map(|job| JobRecord::clone(job))
    }

}
