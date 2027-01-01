use super::*;

impl ExecutionStore {
    pub fn status(&self, execution_ref: &str) -> io::Result<ExecutionSnapshot> {
        self.observe_record(self.load_record(execution_ref)?)
    }

    /// Observational status for read-only projections. Terminal input
    /// reclamation belongs to ordinary status/reconciliation, not this read.
    pub fn status_read_only(&self, execution_ref: &str) -> io::Result<ExecutionSnapshot> {
        self.observe_record(self.load_record_read_only(execution_ref)?)
    }

    fn observe_record(&self, record: ExecutionRecord) -> io::Result<ExecutionSnapshot> {
        let dir = self.execution_directory(&record.execution_ref)?;
        let worker_lock_held = lock_is_held(&dir.join("worker.lock"))?;
        let fresh = record
            .heartbeat_at_unix_ms
            .is_some_and(|v| unix_millis().is_ok_and(|now| now >= v && now - v <= 5_000));
        let worker_alive = record
            .worker
            .as_ref()
            .is_some_and(|v| platform::observe_process(v) == ProcessObservation::Alive);
        let members_alive = if matches!(record.request, ExecutionRequest::RemoteStart(_)) {
            super::super::remote_controller::confirmed_live(self, &record)?
        } else {
            record
                .process
                .as_ref()
                .is_some_and(|v| platform::observe_process(v) == ProcessObservation::Alive)
                || record
                    .observed_members
                    .iter()
                    .any(|v| platform::observe_process(v) == ProcessObservation::Alive)
        };
        let confirmed_live = record.state == ExecutionState::Running
            && record.receipt.is_none()
            && worker_lock_held
            && worker_alive
            && fresh
            && members_alive;
        let observation = if record.receipt.is_some() {
            ExecutionObservation::Terminal
        } else if confirmed_live {
            ExecutionObservation::ConfirmedLive
        } else if record.state == ExecutionState::Prepared
            || (record.state == ExecutionState::Starting && worker_lock_held && worker_alive)
        {
            ExecutionObservation::Pending
        } else {
            ExecutionObservation::Unknown
        };
        let scratch = self.scratch_status(&record);
        Ok(ExecutionSnapshot {
            record,
            observation,
            confirmed_live,
            worker_lock_held,
            scratch,
        })
    }
    /// Read only the bounded retained output, never the private command inputs.
    pub fn read_output(&self, execution_ref: &str) -> io::Result<ProcessOutput> {
        let record = self.load_record(execution_ref)?;
        let ExecutionRequest::Start(request) = &record.request else {
            return Err(invalid("bounded output requires a native start request"));
        };
        if record
            .receipt
            .as_ref()
            .and_then(|receipt| receipt.io_result.as_ref())
            .is_some_and(|stats| stats.capture_error.is_some())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "native output capture is incomplete",
            ));
        }
        let options = request
            .io
            .as_ref()
            .ok_or_else(|| invalid("bounded output was not configured"))?;
        let directory = self.execution_directory(execution_ref)?;
        let completed_lengths = record
            .receipt
            .as_ref()
            .and_then(|receipt| receipt.io_result.as_ref())
            .map(|stats| (stats.stored_stdout_bytes, stats.stored_stderr_bytes));
        let mut stats = record
            .receipt
            .as_ref()
            .and_then(|v| v.io_result.clone())
            .or(record.io_progress)
            .unwrap_or_default();
        let mut remaining = options.max_output_bytes as usize;
        let mut read_stream = |name: &str, expected_length: Option<u64>| -> io::Result<String> {
            let mut file = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(directory.join(name))
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return if expected_length.is_some_and(|length| length != 0) {
                        Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "completed execution output is missing; reconciliation required",
                        ))
                    } else {
                        Ok(String::new())
                    };
                }
                Err(error) => return Err(error),
            };
            verify_private_file(&file, true)?;
            let actual_length = file.metadata()?.len();
            if expected_length.is_some_and(|length| actual_length != length) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "completed execution output length changed; reconciliation required",
                ));
            }
            let mut bytes = Vec::new();
            (&mut file)
                .take(options.max_output_bytes + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > options.max_output_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bounded execution log exceeds policy",
                ));
            }
            if expected_length.is_some_and(|length| length != bytes.len() as u64) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "completed execution output length changed; reconciliation required",
                ));
            }
            let mut value = String::from_utf8_lossy(&bytes).into_owned();
            if value.len() > remaining {
                let mut end = remaining;
                while !value.is_char_boundary(end) {
                    end -= 1;
                }
                value.truncate(end);
                stats.truncated = true;
            }
            remaining -= value.len();
            Ok(value)
        };
        let stdout = read_stream("stdout.log", completed_lengths.map(|lengths| lengths.0))?;
        let stderr = read_stream("stderr.log", completed_lengths.map(|lengths| lengths.1))?;
        Ok(ProcessOutput {
            stdout,
            stderr,
            stats,
        })
    }
    /// Reconciliation never launches work. A lost supervisor preserves uncertainty.
    pub fn reconcile(&self, execution_ref: &str) -> io::Result<ExecutionSnapshot> {
        let mut snapshot = self.status(execution_ref)?;
        let mut facts = LostSupervisorFacts {
            request: match &snapshot.record.request {
                ExecutionRequest::Start(_) => LostSupervisorRequest::Start,
                ExecutionRequest::Attach(_) => LostSupervisorRequest::Attach,
                ExecutionRequest::RemoteStart(_) => LostSupervisorRequest::RemoteStart,
            },
            state: snapshot.record.state,
            has_receipt: snapshot.record.receipt.is_some(),
            worker_lock_held: snapshot.worker_lock_held,
            worker: if snapshot.record.worker.is_some() {
                WorkerObservation::NotObserved
            } else {
                WorkerObservation::Missing
            },
            scope: None,
        };
        // At most two observation stages precede one durable action. Keep
        // probes lazy: a remote execution or live worker needs no scope probe.
        loop {
            match lost_supervisor_decision(facts) {
                LostSupervisorDecision::Keep => return Ok(snapshot),
                LostSupervisorDecision::ObserveWorker => {
                    let worker = snapshot
                        .record
                        .worker
                        .as_ref()
                        .expect("an unobserved worker identity is present");
                    facts.worker = WorkerObservation::Observed(platform::observe_process(worker));
                }
                LostSupervisorDecision::ObserveScope => {
                    let rebooted = snapshot
                        .record
                        .worker
                        .as_ref()
                        .is_some_and(|worker| platform::boot_changed(&worker.boot_id));
                    // Preserve both observations and their order, even after a
                    // changed boot and for an attached process.
                    let empty = snapshot
                        .record
                        .tree_scope
                        .as_ref()
                        .is_some_and(platform::scope_proven_empty);
                    facts.scope = Some(LostSupervisorScope { rebooted, empty });
                }
                LostSupervisorDecision::MarkUnknown => {
                    snapshot.record.state = ExecutionState::Unknown;
                    snapshot.record.observation_detail = Some("supervisor lost; checked boot/process identities and owned kernel scope evidence; execution is never replayed and its tree may still exist".into());
                    self.save_record(&snapshot.record)?;
                    snapshot.observation = ExecutionObservation::Unknown;
                    snapshot.confirmed_live = false;
                    return Ok(snapshot);
                }
                LostSupervisorDecision::FinishObservationLost(evidence) => {
                    let dir = self.execution_directory(execution_ref)?;
                    let receipt = CompletionReceipt {
                        // Heartbeat counters remain useful observations, but
                        // they are not final capture lengths after worker loss.
                        io_result: None,
                        execution_ref: execution_ref.into(), node_ref: self.node_ref.clone(),
                        reason: CompletionReason::ObservationLost,
                        started_at_unix_ms: snapshot.record.started_at_unix_ms,
                        finished_at_unix_ms: unix_millis()?, exit_code: None, signal: None,
                        descendant_failure: false, tree_complete: true, process_may_be_running: false,
                        evidence_source: match evidence { LostSupervisorEvidence::BootChanged => "node_boot_changed", LostSupervisorEvidence::EmptyOwnedScope => platform::empty_scope_evidence() }.into(),
                        stdout_path: dir.join("stdout.log"), stderr_path: dir.join("stderr.log"),
                        detail: Some("supervisor result was lost; local execution scope is proven empty, exit status remains unknown".into()),
                    };
                    self.finish(&mut snapshot.record, receipt)?;
                    snapshot.observation = ExecutionObservation::Terminal;
                    snapshot.confirmed_live = false;
                    return Ok(snapshot);
                }
            }
        }
    }
    /// Cancel only a tree this worker launched. PID-only attachment cannot prove tree ownership.
    /// A controller may recover idempotent terminal hooks without launching a
    /// worker. Acknowledge only the exact immutable receipt under the record gate.
    pub fn acknowledge_finalization(
        &self,
        execution_ref: &str,
        receipt: &CompletionReceipt,
    ) -> io::Result<()> {
        let dir = self.execution_directory(execution_ref)?;
        let _gate = lock(&dir.join("record.lock"), true)?.expect("blocking lock");
        let durable: CompletionReceipt = read_json(&dir.join("receipt.json"))?;
        let mut record = self.load_record(execution_ref)?;
        if durable != *receipt
            || durable.execution_ref != execution_ref
            || durable.node_ref != record.executor_node_ref()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "finalization receipt does not match durable evidence",
            ));
        }
        if record.receipt.as_ref() != Some(&durable) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "record receipt does not match durable evidence",
            ));
        }
        record.finalization_pending = false;
        record.finalization_error = None;
        atomic_json(&dir.join("record.json"), &record)
    }

    /// Reports whether all recorded identities of a lost local start are gone: a retry signal for a command
    /// declared repeatable, weaker than `lost_tree_gone` because the root may never have been recorded.
    pub(crate) fn lost_recorded_processes_gone(&self, snapshot: &ExecutionSnapshot) -> bool {
        lost_recorded_processes_gone(&snapshot.record, snapshot.worker_lock_held, platform::observe_process)
    }

    /// A stop of a run may end when nothing of a lost local start is left.
    pub fn lost_tree_gone(&self, snapshot: &ExecutionSnapshot, now_ms: u64) -> bool {
        snapshot.record.state == ExecutionState::Unknown
            && lost_tree_gone(&place_facts(&snapshot.record, now_ms), snapshot.worker_lock_held)
    }

    pub fn cancel(&self, execution_ref: &str) -> io::Result<ExecutionSnapshot> {
        let record = self.load_record(execution_ref)?;
        if matches!(record.request, ExecutionRequest::Attach(_)) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "PID-only attachment cannot cancel an unowned process tree",
            ));
        }
        if record.receipt.is_none() {
            let dir = self.execution_directory(execution_ref)?;
            let _gate = lock(&dir.join("cancel.lock"), true)?.expect("blocking lock");
            let path = dir.join("cancel.json");
            if !path.exists() {
                atomic_json(
                    &path,
                    &serde_json::json!({"requested_at_unix_ms":unix_millis()?}),
                )?;
            }
        }
        self.status(execution_ref)
    }
}
