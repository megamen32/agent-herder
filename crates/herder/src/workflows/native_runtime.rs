use super::*;
#[cfg(test)]
#[path = "native_runtime_tests.rs"]
pub(super) mod tests;

#[derive(Debug, PartialEq, Eq)]
enum ObserveAction {
    Launch,
    Reconcile,
    Progress,
}

fn observe_action(
    state: ExecutionState,
    has_receipt: bool,
    worker_lock_held: bool,
) -> ObserveAction {
    if state == ExecutionState::Prepared && !has_receipt {
        ObserveAction::Launch
    } else if !worker_lock_held && !has_receipt {
        ObserveAction::Reconcile
    } else {
        ObserveAction::Progress
    }
}

#[derive(Debug, PartialEq, Eq)]
enum LaunchFailure {
    SpawnFailed,
    Progress,
    Unavailable,
}

fn launch_failure(cancel: &Result<UnlaunchedCancellation, io::Error>) -> LaunchFailure {
    match cancel {
        Ok(UnlaunchedCancellation::Cancelled(_)) => LaunchFailure::SpawnFailed,
        Ok(UnlaunchedCancellation::AlreadyTerminal(_)) => LaunchFailure::Progress,
        _ => LaunchFailure::Unavailable,
    }
}

enum NativeExecWorker {
    Configured(PathBuf),
    ServiceImage,
}

pub struct NativeExec {
    pub(super) store: ExecutionStore,
    worker: NativeExecWorker,
    pub(super) policy: NativeExecPolicy,
    pub(super) identity: ConnectionIdentity,
    pub(super) instance_ref: String,
}
impl NativeExec {
    pub fn new(
        store: ExecutionStore,
        worker_binary: PathBuf,
        policy: NativeExecPolicy,
        identity: ConnectionIdentity,
        instance_ref: String,
    ) -> Self {
        Self {
            store,
            worker: NativeExecWorker::Configured(worker_binary),
            policy,
            identity,
            instance_ref,
        }
    }
    /// Re-execute the exact service image with its current Linux credentials.
    pub fn new_service_worker(
        store: ExecutionStore,
        policy: NativeExecPolicy,
        identity: ConnectionIdentity,
        instance_ref: String,
    ) -> Self {
        Self {
            store,
            worker: NativeExecWorker::ServiceImage,
            policy,
            identity,
            instance_ref,
        }
    }
    pub(super) fn authorize_identity(&self) -> Result<(), ExecError> {
        self.policy.authorize_identity(self.identity())
    }

    pub(super) fn validate_resume_output(&self, descriptor: &PreparedExec) -> Result<(), &'static str> {
        let snapshot = self.store.status(&descriptor.execution_id)
            .map_err(|_| "exec_reconcile_required")?;
        if snapshot.record.receipt.is_some() && self.store.read_output(&descriptor.execution_id).is_err() {
            return Err("exec_reconcile_required");
        }
        Ok(())
    }

    pub fn identity(&self) -> &ConnectionIdentity {
        &self.identity
    }
    pub fn instance_ref(&self) -> &str {
        &self.instance_ref
    }
    pub fn policy_generation(&self) -> &str {
        self.policy.generation()
    }

    pub(super) fn scope(&self, run_id: &str) -> String {
        format!("workflow:{}:{run_id}", self.instance_ref)
    }
    pub(super) fn verify_principal(&self, owner: &str) -> Result<(), ExecError> {
        if principal(&self.identity) != Some(owner) {
            return Err(ExecError::new(
                "exec_not_authorized",
                "workflow owner identity changed",
            ));
        }
        self.policy.authorize_identity(&self.identity)
    }
    pub(super) fn verify_descriptor(
        &self,
        owner: &str,
        run_id: &str,
        descriptor: &PreparedExec,
    ) -> Result<(), ExecError> {
        self.verify_principal(owner)?;
        if descriptor.principal != owner
            || descriptor.instance != self.instance_ref
            || descriptor.run_id != run_id
            || descriptor.policy_generation != self.policy.generation()
            || execution_ref_for(owner, &self.scope(run_id), &descriptor.step_key)
                != descriptor.execution_id
        {
            return Err(ExecError::new(
                "exec_not_authorized",
                "execution owner or trusted policy generation changed",
            )
            .with_execution_id(&descriptor.execution_id));
        }
        Ok(())
    }
    fn spec_hash(&self, owner: &str, run_id: &str, step_key: &str, hash: &str) -> String {
        self.spec_hash_for_generation(owner, run_id, step_key, hash, self.policy.generation())
    }
    fn spec_hash_for_generation(
        &self,
        owner: &str,
        run_id: &str,
        step_key: &str,
        hash: &str,
        generation: &str,
    ) -> String {
        hex_digest(
            &serde_json::to_vec(&(
                owner,
                &self.instance_ref,
                run_id,
                step_key,
                hash,
                generation,
            ))
            .expect("strings serialize"),
        )
    }
    pub(super) fn verify_record(
        &self,
        descriptor: &PreparedExec,
        record: &ExecutionRecord,
    ) -> Result<(), ExecError> {
        let valid = record.execution_ref == descriptor.execution_id
            && record.principal_ref == descriptor.principal
            && record.session_ref == self.scope(&descriptor.run_id)
            && record.request_key == descriptor.step_key
            && matches!(&record.request, ExecutionRequest::Start(request) if request.io.as_ref().is_some_and(|options| options.spec_hash == self.spec_hash_for_generation(&descriptor.principal, &descriptor.run_id, &descriptor.step_key, &descriptor.options_hash, &descriptor.policy_generation)));
        if valid {
            Ok(())
        } else {
            Err(ExecError::new(
                "exec_idempotency_conflict",
                "execution receipt does not match this workflow step",
            )
            .with_execution_id(&descriptor.execution_id))
        }
    }

    /// Prepare without spawning. The caller persists a sanitized workflow
    /// suspension before invoking this method, and retains the returned receipt.
    pub fn prepare(
        &self,
        owner: &str,
        run_id: &str,
        step_key: &str,
        args: &Value,
    ) -> Result<PreparedExec, ExecError> {
        self.verify_principal(owner)?;
        let options: ExecOptions = serde_json::from_value(args.clone()).map_err(|_| {
            ExecError::new(
                "exec_invalid_arguments",
                "exec requires valid argv, cwd, stdin, env and numeric limits",
            )
        })?;
        let mut validated = self.policy.authorize(&self.identity, &options)?;
        let options_hash = options_hash(args);
        let execution_id = execution_ref_for(owner, &self.scope(run_id), step_key);
        let descriptor = PreparedExec {
            execution_id: execution_id.clone(),
            options_hash: options_hash.clone(),
            principal: owner.into(),
            instance: self.instance_ref.clone(),
            run_id: run_id.into(),
            step_key: step_key.into(),
            policy_generation: validated.policy_generation,
            timeout_ms: validated.timeout_ms,
        };
        // Absolute deadline belongs to the original durable record, never to a replay.
        match self.store.status(&execution_id) {
            Ok(snapshot) => {
                self.verify_record(&descriptor, &snapshot.record)?;
                return Ok(descriptor);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(unavailable(&execution_id)),
        }
        validated.io.spec_hash = self.spec_hash(owner, run_id, step_key, &options_hash);
        let request = StartRequest {
            scratch: None,
            principal_ref: owner.into(),
            session_ref: self.scope(run_id),
            request_key: step_key.into(),
            argv: validated.argv,
            cwd: validated.cwd,
            deadline_unix_ms: Some(super::super::unix_ms().saturating_add(validated.timeout_ms)),
            stop_grace_ms: crate::process::default_stop_grace(),
            io: Some(validated.io),
        };
        self.store
            .prepare_start_limited(request, validated.limits)
            .map_err(|error| {
                let code = match error.kind() {
                    io::ErrorKind::WouldBlock => "exec_resource_exhausted",
                    io::ErrorKind::AlreadyExists => "exec_idempotency_conflict",
                    io::ErrorKind::InvalidInput => "exec_invalid_arguments",
                    io::ErrorKind::PermissionDenied => "exec_not_authorized",
                    _ => "exec_reconcile_required",
                };
                ExecError::new(code, "native execution admission could not be completed")
                    .with_execution_id(&execution_id)
            })?;
        Ok(descriptor)
    }

    /// Launch only Prepared executions; all other states are observations of
    /// the original worker. This method never retries a command after Starting.
    pub fn observe_or_start(
        &self,
        owner: &str,
        run_id: &str,
        descriptor: &PreparedExec,
    ) -> Result<ExecProgress, ExecError> {
        self.verify_descriptor(owner, run_id, descriptor)?;
        let mut snapshot = self
            .store
            .status(&descriptor.execution_id)
            .map_err(|_| unavailable(&descriptor.execution_id))?;
        self.verify_record(descriptor, &snapshot.record)?;
        if observe_action(
            snapshot.record.state,
            snapshot.record.receipt.is_some(),
            snapshot.worker_lock_held,
        ) == ObserveAction::Launch
        {
            let launch = match &self.worker {
                NativeExecWorker::Configured(binary) => {
                    self.store.launch_prepared(&descriptor.execution_id, binary)
                }
                NativeExecWorker::ServiceImage => self
                    .store
                    .launch_prepared_with_service_image(&descriptor.execution_id),
            };
            snapshot = match launch {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    let cancellation = self.store.try_cancel_unlaunched(&descriptor.execution_id);
                    return match launch_failure(&cancellation) {
                        LaunchFailure::SpawnFailed => Err(ExecError::new(
                            "exec_spawn_failed",
                            format!(
                                "native process supervisor launch failed: {}",
                                error.to_string().chars().take(1024).collect::<String>()
                            ),
                        )
                        .with_execution_id(&descriptor.execution_id)),
                        LaunchFailure::Progress => match cancellation {
                            Ok(UnlaunchedCancellation::AlreadyTerminal(snapshot)) => {
                                self.progress(descriptor, snapshot)
                            }
                            _ => unreachable!(),
                        },
                        LaunchFailure::Unavailable => Err(unavailable(&descriptor.execution_id)),
                    };
                }
            };
        } else if observe_action(
            snapshot.record.state,
            snapshot.record.receipt.is_some(),
            snapshot.worker_lock_held,
        ) == ObserveAction::Reconcile
        {
            snapshot = self
                .store
                .reconcile(&descriptor.execution_id)
                .map_err(|_| unavailable(&descriptor.execution_id))?;
        }
        self.progress(descriptor, snapshot)
    }

    pub fn result(
        &self,
        owner: &str,
        run_id: &str,
        descriptor: &PreparedExec,
    ) -> Result<ExecResult, ExecError> {
        self.verify_descriptor(owner, run_id, descriptor)?;
        let snapshot = self
            .store
            .status(&descriptor.execution_id)
            .map_err(|_| unavailable(&descriptor.execution_id))?;
        self.verify_record(descriptor, &snapshot.record)?;
        match self.progress(descriptor, snapshot)? {
            ExecProgress::Completed(result) => Ok(result),
            ExecProgress::Pending(_) => Err(unavailable(&descriptor.execution_id)),
        }
    }

    pub fn status(
        &self,
        owner: &str,
        run_id: &str,
        descriptor: &PreparedExec,
    ) -> Result<Value, ExecError> {
        self.verify_descriptor(owner, run_id, descriptor)?;
        let snapshot = self
            .store
            .status(&descriptor.execution_id)
            .map_err(|_| unavailable(&descriptor.execution_id))?;
        self.verify_record(descriptor, &snapshot.record)?;
        Ok(status_value(
            descriptor,
            &snapshot.record,
            super::super::unix_ms(),
        ))
    }

    /// Recover the prepare -> workflow-snapshot crash window using the exact
    /// existing runtime key. This is an observation, never an execution start.
    pub(super) fn recover_descriptor(
        &self,
        owner: &str,
        run_id: &str,
        step_key: &str,
        options_hash: &str,
        generation: &str,
    ) -> Result<Option<PreparedExec>, ExecError> {
        self.verify_stop_owner(owner)?;
        let execution_id = execution_ref_for(owner, &self.scope(run_id), step_key);
        let snapshot = match self.store.status(&execution_id) {
            Ok(snapshot) => snapshot,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(unavailable(&execution_id)),
        };
        let descriptor = PreparedExec {
            execution_id,
            options_hash: options_hash.into(),
            principal: owner.into(),
            instance: self.instance_ref.clone(),
            run_id: run_id.into(),
            step_key: step_key.into(),
            policy_generation: generation.into(),
            // Only cancellation diagnostics use this reconstructed duration;
            // the authoritative absolute deadline remains in the process record.
            timeout_ms: snapshot
                .record
                .request
                .deadline()
                .unwrap_or(snapshot.record.created_at_unix_ms)
                .saturating_sub(snapshot.record.created_at_unix_ms),
        };
        self.verify_record(&descriptor, &snapshot.record)?;
        Ok(Some(descriptor))
    }
}

pub(super) fn signal_name(signal: i32) -> String {
    match signal {
        libc::SIGTERM => "SIGTERM".into(),
        libc::SIGKILL => "SIGKILL".into(),
        libc::SIGINT => "SIGINT".into(),
        libc::SIGPIPE => "SIGPIPE".into(),
        libc::SIGSEGV => "SIGSEGV".into(),
        libc::SIGABRT => "SIGABRT".into(),
        _ => format!("SIG{signal}"),
    }
}
pub(super) fn status_value(
    descriptor: &PreparedExec,
    record: &ExecutionRecord,
    now_ms: u64,
) -> Value {
    let state = match record.receipt.as_ref().map(|receipt| receipt.reason) {
        Some(CompletionReason::Exited) => "completed",
        Some(CompletionReason::Cancelled) => "cancelled",
        Some(CompletionReason::TimedOut) => "timed_out",
        Some(
            CompletionReason::LaunchFailed
            | CompletionReason::LeaseLost
            | CompletionReason::StorageDenied
            | CompletionReason::StoragePressure,
        ) => "failed",
        Some(CompletionReason::ObservationLost) => "reconcile_required",
        None => match record.state {
            ExecutionState::Prepared => "prepared",
            ExecutionState::Starting => "starting",
            ExecutionState::Running => "running",
            ExecutionState::Finished => "completed",
            ExecutionState::Unknown => "reconcile_required",
        },
    };
    let stats = record
        .receipt
        .as_ref()
        .and_then(|receipt| receipt.io_result.as_ref())
        .or(record.io_progress.as_ref());
    let started_at = record
        .started_at_unix_ms
        .and_then(|time| i64::try_from(time).ok())
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|time| time.to_rfc3339());
    json!({"kind":"exec","executionId":descriptor.execution_id,"state":state,
        "startedAt":started_at,"elapsedMs":elapsed_ms(record.started_at_unix_ms, record.receipt.as_ref().map(|receipt| receipt.finished_at_unix_ms), now_ms),
        "timeoutMs":descriptor.timeout_ms,"stdoutBytes":stats.map_or(0, |stats| stats.stdout_bytes),"stderrBytes":stats.map_or(0, |stats| stats.stderr_bytes),
        "outputError":stats.and_then(|stats| stats.capture_error.as_deref())})
}
