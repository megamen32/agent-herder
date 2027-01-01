use super::*;

impl WorkflowApplication {
    /// Let `herder()` reads run through the owner's own application under the host identity.
    pub fn attach_reads(&self, reads: Arc<dyn ApplicationPort>) -> bool {
        self.host
            .as_ref()
            .is_some_and(|host| host.reads.set(reads).is_ok())
    }

    pub fn workflow_jobs_path(database: &Path) -> std::path::PathBuf {
        database.with_extension("workflow-jobs.json")
    }

    /// Both the workflow engine and the owner's wait tools open this store.
    pub fn open_jobs(database: &Path) -> io::Result<JobRegistry> {
        let queued = |job: &JobRecord| {
            signed_finding(job)
                || job
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata["native_exec_protocol"] == 1 || metadata["source"].is_string())
        };
        // A finished repair still guards its pull request and worktree against the next one.
        JobRegistry::open_with_history(Self::workflow_jobs_path(database), queued, |job| {
            !job.request_key.starts_with("coderabbit-fix") && !publication_pending(job) && repair_worker(job).is_none()
        })
    }

    pub fn read_job(database: &Path, id: &str) -> io::Result<Option<JobRecord>> {
        JobRegistry::read_job(&Self::workflow_jobs_path(database), id)
    }

    pub fn job_owner(job: &JobRecord) -> Option<&str> {
        job.metadata.as_ref()?.get("owner_instance_id")?.as_str()
    }

    pub fn open(database: &Path) -> io::Result<Self> {
        Self::open_with_jobs(database, Arc::new(Self::open_jobs(database)?))
    }

    pub fn open_with_jobs(database: &Path, jobs: Arc<JobRegistry>) -> io::Result<Self> {
        let workflows = WorkflowRepository::open(database.with_extension("workflows.json"))?;
        let blocks = BlockRepository::open(database.with_extension("blocks.json"))?;
        Ok(Self {
            workflows,
            blocks,
            jobs,
            host: None,
            owns_legacy_jobs: true,
            inflight: Arc::new(Mutex::new(BTreeMap::new())),
            remote_paces: Arc::default(),
            aborts: Arc::new(Mutex::new(BTreeMap::new())),
            slots: Arc::new(Mutex::new(ModelSlots::default())),
            #[cfg(test)]
            immediate_test_effect: None,
            #[cfg(test)]
            synchronous_test_gate: None,
            #[cfg(test)]
            immediate_test_write: None,
            #[cfg(test)]
            immediate_test_before_dispatch: None,
            #[cfg(test)]
            browser_test_call: None,
            resource_transport: None,
            native_exec: None,
            run_directory: database.with_extension("workflow-runs"),
            session_db: Some(database.to_path_buf()),
            #[cfg(target_os = "linux")]
            isolated_repair: coderabbit::OwnerRepair::configured()?.map(Arc::new),
        })
    }

    /// Owner start: saved copies of the workflow files follow this release. Lines to print.
    pub fn sync_release_workflows_at_startup(&self) -> Vec<String> {
        let mut lines = self.workflows.sync_release_workflows();
        #[cfg(unix)]
        lines.extend(memory_tidy::install(self));
        #[cfg(unix)]
        if self.owner_instance() == Some("opencode-noticeplace-local")
            && let Err(error) = self.workflows.install_skill_review()
        {
            lines.push(format!("attention: skill-review not saved: {error}"));
        }
        lines
    }

    pub fn with_host(mut self, host: WorkflowHost) -> Self {
        self.host = Some(Arc::new(host));
        self
    }

    /// Trusted launch-profile configuration; workflow source cannot enable this capability.
    pub fn with_native_exec(mut self, executor: Arc<NativeExec>) -> Self {
        self.native_exec = Some(executor);
        self
    }

    pub(super) fn owner_identity(&self) -> Option<&ConnectionIdentity> {
        self.host.as_ref().map(|host| &host.identity).or_else(|| {
            self.native_exec
                .as_ref()
                .map(|executor| executor.identity())
        })
    }

    pub(super) fn owner_instance(&self) -> Option<&str> {
        self.host
            .as_ref()
            .map(|host| host.instance_ref.as_str())
            .or_else(|| {
                self.native_exec
                    .as_ref()
                    .map(|executor| executor.instance_ref())
            })
    }

    pub(super) fn owner_principal(&self) -> Option<&str> {
        self.owner_identity().and_then(native_exec::principal)
    }

    pub(super) fn caller_owns_job(&self, identity: &ConnectionIdentity, job: &JobRecord) -> bool {
        // Legacy workflows share owner-authorized status/cancellation across
        // profiles. Only native-enabled runs also require their exact executor.
        workflow_job_access_allowed(
            native_exec::principal(identity),
            self.owner_principal(),
            job.metadata
                .as_ref()
                .and_then(|metadata| metadata["owner_principal"].as_str()),
            job.metadata
                .as_ref()
                .is_some_and(|metadata| metadata["native_exec_policy"].is_string()),
            self.owns_job(job),
        )
    }

    pub(super) fn authorize_run_access(&self, identity: &ConnectionIdentity, id: &str) -> Result<(), CallToolResult> {
        let job = self.jobs.get(id)
            .map_err(|_| Self::error("workflow_store_unavailable"))?
            .ok_or_else(|| Self::error("workflow_run_not_found"))?;
        if !self.caller_owns_job(identity, &job) {
            return Err(Self::error("unauthorized"));
        }
        self.authorize_exec_job(&job)
            .map_err(|error| CallToolResult::structured_error(json!(error)))
    }

    pub fn with_resource_transport(
        mut self,
        transport: Arc<dyn WorkflowResourceTransport>,
    ) -> Self {
        self.resource_transport = Some(transport);
        self
    }

    pub fn start_tick(self: &Arc<Self>) {
        let application = Arc::clone(self);
        tokio::spawn(async move {
            let mut sweep = archive_sweep::Sweep::default();
            loop {
                application.tick();
                sweep.tick(&application);
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        });
    }

    pub fn with_legacy_jobs(mut self, owns_legacy_jobs: bool) -> Self {
        self.owns_legacy_jobs = owns_legacy_jobs;
        self
    }

    pub(super) fn owns_job(&self, job: &JobRecord) -> bool {
        match Self::job_owner(job) {
            Some(owner) => self.owner_instance() == Some(owner),
            None => self.owns_legacy_jobs,
        }
    }

    pub(super) fn clone_for_task(&self) -> Arc<Self> {
        Arc::new(Self {
            workflows: self.workflows.clone(),
            blocks: self.blocks.clone(),
            jobs: Arc::clone(&self.jobs),
            host: self.host.clone(),
            owns_legacy_jobs: self.owns_legacy_jobs,
            inflight: Arc::clone(&self.inflight),
            remote_paces: Arc::clone(&self.remote_paces),
            aborts: Arc::clone(&self.aborts),
            slots: Arc::clone(&self.slots),
            #[cfg(test)]
            immediate_test_effect: self.immediate_test_effect.clone(),
            #[cfg(test)]
            synchronous_test_gate: self.synchronous_test_gate.clone(),
            #[cfg(test)]
            immediate_test_write: self.immediate_test_write.clone(),
            #[cfg(test)]
            immediate_test_before_dispatch: self.immediate_test_before_dispatch.clone(),
            #[cfg(test)]
            browser_test_call: self.browser_test_call.clone(),
            resource_transport: self.resource_transport.clone(),
            native_exec: self.native_exec.clone(),
            run_directory: self.run_directory.clone(),
            session_db: self.session_db.clone(),
            #[cfg(target_os = "linux")]
            isolated_repair: self.isolated_repair.clone(),
        })
    }

    pub(super) fn error(code: &str) -> CallToolResult {
        CallToolResult::structured_error(json!({"code": code, "effect": "none"}))
    }

    /// The same refusal with the reason a script author can act on, bounded to stay readable.
    pub(super) fn detailed_error(code: &str, message: &str) -> CallToolResult {
        let message = message.trim();
        let end = message
            .char_indices()
            .nth(2000)
            .map_or(message.len(), |(index, _)| index);
        CallToolResult::structured_error(json!({
            "code": code,
            "effect": "none",
            "message": &message[..end],
        }))
    }
}
