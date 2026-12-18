use super::*;

impl ExecutionStore {
    pub(crate) fn launch_worker(
        &self,
        execution_ref: &str,
        worker_binary: Option<&Path>,
        backend: WorkerBackend,
    ) -> io::Result<ExecutionSnapshot> {
        let dir = self.execution_directory(execution_ref)?;
        // Shares its admission boundary with try_cancel_unlaunched. A worker
        // additionally owns worker.lock before reading or changing Prepared.
        let _launch_guard = lock(&dir.join("launch.lock"), true)?.expect("blocking lock");
        let record = self.load_record(execution_ref)?;
        let remote = matches!(record.request, ExecutionRequest::RemoteStart(_));
        if record.state != ExecutionState::Prepared
            && !(record.receipt.is_some() && record.finalization_pending)
            && !remote
        {
            return self.reconcile(execution_ref);
        }
        if remote && lock_is_held(&dir.join("worker.lock"))? {
            return self.status(execution_ref);
        }
        let worker_binary = worker_launch::executable(worker_binary, backend, remote)?;
        #[cfg(target_os = "linux")]
        if backend == WorkerBackend::LaunchdUser {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "launchd backend requires macOS",
            ));
        }
        #[cfg(target_os = "macos")]
        {
            if backend == WorkerBackend::SystemdUser {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "systemd backend requires Linux",
                ));
            }
            // A finalization-only helper never spawns the command and needs no new
            // launchd job. The original LaunchOnlyOnce job must never be restarted.
            if record.receipt.is_none() && !remote {
                if backend != WorkerBackend::Direct {
                    platform::launch_worker(self, execution_ref, &worker_binary, &_launch_guard)?;
                    return self.status(execution_ref);
                }
                if matches!(record.request, ExecutionRequest::Start(_)) {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "macOS supervised commands require a private launchd coalition",
                    ));
                }
            }
        }
        let log = open_private(&dir.join("supervisor.log"), true, true)?;
        let user_runtime = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
        let systemd_available = Path::new("/usr/bin/systemd-run").is_file()
            && fs::metadata(&user_runtime).is_ok_and(|m| m.uid() == unsafe { libc::geteuid() })
            && user_runtime.join("bus").exists();
        if backend == WorkerBackend::SystemdUser && !systemd_available {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "owned systemd user manager unavailable",
            ));
        }
        // The central remote controller is an observer, not the protected
        // process tree. Restarting it must not restart a one-shot command unit.
        let use_systemd = !remote && backend != WorkerBackend::Direct && systemd_available;
        let mut command = worker_launch::command(
            self, &record, &dir, &worker_binary, &user_runtime, use_systemd,
        )?;
        command
            .arg("--store")
            .arg(&self.root)
            .arg("--execution")
            .arg(execution_ref)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log));
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        if record.receipt.is_none() {
            let marker = serde_json::json!({"version":1,"execution_ref":execution_ref});
            match read_json::<serde_json::Value>(&dir.join("launch.json")) {
                Ok(saved) if saved == marker => (),
                Ok(_) => return Err(conflict("launch admission identity mismatch")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    atomic_json(&dir.join("launch.json"), &marker)?;
                }
                Err(e) => return Err(e),
            }
        }
        let mut worker = match command.spawn() {
            Ok(worker) => worker,
            Err(error) => {
                // Direct spawn's exec barrier proves the supervisor never ran.
                // Preserve launch admission and a terminal receipt under the
                // same lock; do not make an ambiguous attempt replayable.
                if !use_systemd && !remote && record.receipt.is_none() {
                    // A previous supervisor may have spawned successfully and
                    // acquired worker.lock after our original Prepared snapshot.
                    // Never publish a tree-complete LaunchFailed over that worker.
                    let Some(_worker_gate) = lock(&dir.join("worker.lock"), false)? else {
                        return Err(error);
                    };
                    let mut record = self.load_record(execution_ref)?;
                    if record.state != ExecutionState::Prepared || record.receipt.is_some() {
                        return Err(error);
                    }
                    let receipt = CompletionReceipt {
                        execution_ref: execution_ref.into(),
                        node_ref: self.node_ref.clone(),
                        reason: CompletionReason::LaunchFailed,
                        started_at_unix_ms: None,
                        finished_at_unix_ms: unix_millis()?,
                        exit_code: None,
                        signal: None,
                        descendant_failure: false,
                        tree_complete: true,
                        process_may_be_running: false,
                        evidence_source: "direct_supervisor_spawn_refused".into(),
                        stdout_path: dir.join("stdout.log"),
                        stderr_path: dir.join("stderr.log"),
                        detail: Some(format!("supervisor spawn failed: {error}")),
                        io_result: record.io_progress.clone(),
                    };
                    self.finish(&mut record, receipt)?;
                }
                return Err(error);
            }
        };
        // Do not retain the MCP request or leave a zombie if this control plane lives.
        let _ = std::thread::Builder::new()
            .name("herder-execution-reaper".into())
            .spawn(move || {
                let _ = worker.wait();
            });
        self.status(execution_ref)
    }

    /// Publish a no-effect cancellation only while command admission is still
    /// provably unused. This does not write cancel.json or signal a process.
    /// Launch markers, an active worker, uncertain states, and Attach are refused.
    pub fn try_cancel_unlaunched(&self, execution_ref: &str) -> io::Result<UnlaunchedCancellation> {
        let dir = self.execution_directory(execution_ref)?;
        enum Proof {
            NotProven,
            Cancelled,
            AlreadyTerminal,
        }
        let outcome = (|| -> io::Result<Proof> {
            let Some(_launch) = lock(&dir.join("launch.lock"), false)? else {
                return Ok(Proof::NotProven);
            };
            let Some(_worker) = lock(&dir.join("worker.lock"), false)? else {
                return Ok(Proof::NotProven);
            };
            let gate = lock(&dir.join("record.lock"), true)?.expect("blocking lock");
            let mut record = self.load_record(execution_ref)?;
            if !matches!(record.request, ExecutionRequest::Start(_)) {
                return Ok(Proof::NotProven);
            }
            if record.receipt.is_some() {
                return Ok(Proof::AlreadyTerminal);
            }
            if record.state != ExecutionState::Prepared
                || record.worker.is_some()
                || record.tree_scope.is_some()
                || record.process.is_some()
                || record.started_at_unix_ms.is_some()
                || record.heartbeat_at_unix_ms.is_some()
                || record.root_exit.is_some()
                || !record.observed_members.is_empty()
            {
                return Ok(Proof::NotProven);
            }
            for name in [
                "launch.json",
                "launchd.json",
                "launchd.plist",
                "stdout.log",
                "stderr.log",
            ] {
                match fs::symlink_metadata(dir.join(name)) {
                    Ok(_) => return Ok(Proof::NotProven),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
            }
            let receipt = CompletionReceipt {
                io_result: record.io_progress.clone(),
                execution_ref: execution_ref.into(),
                node_ref: self.node_ref.clone(),
                reason: CompletionReason::Cancelled,
                started_at_unix_ms: None,
                finished_at_unix_ms: unix_millis()?,
                exit_code: None,
                signal: None,
                descendant_failure: false,
                tree_complete: true,
                process_may_be_running: false,
                evidence_source: "herder_prepared_execution_fenced_before_launch".into(),
                stdout_path: dir.join("stdout.log"),
                stderr_path: dir.join("stderr.log"),
                detail: Some(
                    "cancelled before any supervisor launch admission; no command effect".into(),
                ),
            };
            let expected = receipt.clone();
            self.finish_locked(&mut record, receipt, &gate)?;
            Ok(if record.receipt.as_ref() == Some(&expected) {
                Proof::Cancelled
            } else {
                Proof::AlreadyTerminal
            })
        })()?;
        // Release all operation locks before reporting a fresh snapshot or
        // letting the caller perform ordinary resource finalization hooks.
        let snapshot = self.status(execution_ref)?;
        Ok(match outcome {
            Proof::Cancelled => UnlaunchedCancellation::Cancelled(snapshot),
            Proof::AlreadyTerminal => UnlaunchedCancellation::AlreadyTerminal(snapshot),
            // A terminal receipt is immutable proof even while a finalization-only
            // worker still holds worker.lock. Attach never gains no-effect proof.
            Proof::NotProven
                if matches!(snapshot.record.request, ExecutionRequest::Start(_))
                    && snapshot.record.receipt.is_some() =>
            {
                UnlaunchedCancellation::AlreadyTerminal(snapshot)
            }
            Proof::NotProven => UnlaunchedCancellation::NotProven(snapshot),
        })
    }
}
