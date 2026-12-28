use super::*;

pub(super) fn supervise_command(
    store: &ExecutionStore,
    mut record: ExecutionRecord,
    request: StartRequest,
    hooks: &mut dyn ExecutionHooks,
) -> io::Result<WorkerOutcome> {
    if store.cancellation_requested(&record.execution_ref)? {
        finish(
            store,
            &mut record,
            hooks,
            CompletionReason::Cancelled,
            true,
            false,
            Some("cancelled before command spawn".into()),
        )?;
        return Ok(WorkerOutcome::Completed);
    }
    if request
        .deadline_unix_ms
        .is_some_and(|v| unix_millis().is_ok_and(|now| now >= v))
    {
        finish(
            store,
            &mut record,
            hooks,
            CompletionReason::TimedOut,
            true,
            false,
            Some("absolute deadline reached before command spawn".into()),
        )?;
        return Ok(WorkerOutcome::Completed);
    }
    if let Err(error) = platform::initialize_supervision(record.tree_scope.as_ref()) {
        finish(
            store,
            &mut record,
            hooks,
            CompletionReason::LaunchFailed,
            true,
            false,
            Some(bounded_detail(error)),
        )?;
        return Ok(WorkerOutcome::Completed);
    }
    if let Err(error) = super::super::remote_deadline::admit(store, &record) {
        finish(
            store,
            &mut record,
            hooks,
            CompletionReason::LaunchFailed,
            true,
            false,
            Some(bounded_detail(error)),
        )?;
        return Ok(WorkerOutcome::Completed);
    }
    let remote_permit = super::super::remote_deadline::spawn_cutoff(store, &record)?;
    let directory = store.execution_directory(&record.execution_ref)?;
    let mut native_logs = None;
    let mut native_options = None;
    let mut isolated_launch = None;
    let spawn = (|| {
        let stdout = open_private(&directory.join("stdout.log"), true, true)?;
        let stderr = open_private(&directory.join("stderr.log"), true, true)?;
        let options = request
            .io
            .as_ref()
            .map(|options| super::super::native_io::load_input(&directory, options))
            .transpose()?;
        let native = options.is_some();
        let pinned_cwd = if native {
            if request.cwd.canonicalize()? != request.cwd {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "native cwd identity changed",
                ));
            }
            Some(
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(&request.cwd)?,
            )
        } else {
            None
        };
        let mut command = match options.as_ref().and_then(|options| {
            options
                .isolation
                .as_ref()
                .map(|isolation| (options, isolation))
        }) {
            Some((options, isolation)) => {
                let (command, observation) = super::super::isolation::command_observed(
                    &request.argv,
                    &request.cwd,
                    isolation,
                    &options.env,
                    request.deadline_unix_ms,
                )?;
                isolated_launch = Some(observation);
                command
            }
            None => {
                let mut command = Command::new(&request.argv[0]);
                command.args(&request.argv[1..]).current_dir(&request.cwd);
                if let Some(options) = &options {
                    command.env_clear().envs(&options.env);
                } else {
                    command.env("HERDER_EXECUTION_REF", &record.execution_ref);
                }
                command
            }
        };
        if native {
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            native_logs = Some((stdout, stderr));
        } else {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(stderr));
        }
        if !native {
            if let Some(scratch) = hooks.scratch_directory() {
                command.env("HERDER_SCRATCH_DIR", scratch);
            } else {
                command.env_remove("HERDER_SCRATCH_DIR");
            }
        }
        native_options = options;
        let deadline = request.deadline_unix_ms;
        unsafe {
            command.pre_exec(move || {
                if native {
                    // Service managers may supply a permissive mask. Native
                    // commands start with private creation permissions on every
                    // backend; a program can explicitly change its own mask.
                    libc::umask(0o077);
                    #[cfg(target_os = "linux")]
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if let Some(cwd) = &pinned_cwd
                        && libc::fchdir(cwd.as_raw_fd()) != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                }
                if let Some(cutoff) = remote_permit
                    && super::super::remote_deadline::boot_millis()? >= cutoff
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "remote_start_permit_expired",
                    ));
                }
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                // Last boundary before exec, after all input/mount/cwd work.
                // clock_gettime is async-signal-safe; no allocator or Rust
                // clock initialization is permitted in this forked child.
                if let Some(deadline) = deadline {
                    let mut time: libc::timespec = std::mem::zeroed();
                    if libc::clock_gettime(libc::CLOCK_REALTIME, &mut time) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    let now = (time.tv_sec as u64)
                        .saturating_mul(1000)
                        .saturating_add(time.tv_nsec as u64 / 1_000_000);
                    if now >= deadline {
                        return Err(io::Error::from_raw_os_error(libc::ETIMEDOUT));
                    }
                }
                Ok(())
            });
        }
        command.spawn()
    })();
    let mut child = match spawn {
        Ok(child) => child,
        Err(error) => {
            let reason = if error.raw_os_error() == Some(libc::ETIMEDOUT)
                && request
                    .deadline_unix_ms
                    .is_some_and(|deadline| unix_millis().is_ok_and(|now| now >= deadline))
            {
                CompletionReason::TimedOut
            } else {
                CompletionReason::LaunchFailed
            };
            finish(
                store,
                &mut record,
                hooks,
                reason,
                true,
                false,
                Some(bounded_detail(error)),
            )?;
            return Ok(WorkerOutcome::Completed);
        }
    };
    let mut io_failure = None;
    let mut capture = match (native_logs, &native_options) {
        (Some((stdout, stderr)), Some(options)) => {
            match super::super::native_io::Capture::attach(&mut child, stdout, stderr, options) {
                Ok(capture) => Some(capture),
                Err(error) => {
                    // Use the ordinary supervised stop path below, including
                    // adopted descendants and the kernel empty-tree proof.
                    io_failure = Some(bounded_detail(error));
                    None
                }
            }
        }
        _ => None,
    };
    if native_options.take().is_some() {
        // The worker has taken the input; recovery observes its execution and
        // never needs to replay these bytes. Its digest remains in the record.
        let _ = std::fs::remove_file(directory.join("input.json"));
    }
    record.started_at_unix_ms = Some(unix_millis()?);
    record.process = platform::capture_process(child.id(), store.node_ref()).ok();
    record.state = ExecutionState::Running;
    record.heartbeat_at_unix_ms = Some(unix_millis()?);
    store.save_record(&record)?;
    let mut descendant_failure = false;
    let mut stop = io_failure.map(|detail| {
        (
            CompletionReason::ObservationLost,
            record
                .started_at_unix_ms
                .unwrap_or(record.created_at_unix_ms),
            detail,
        )
    });
    let mut last_saved = 0_u64;
    loop {
        let now = unix_millis()?;
        // These observations happen once every cycle, including during a stop.
        let isolation_failure = isolated_launch
            .as_mut()
            .and_then(|observation| observation.poll().err())
            .map(bounded_detail);
        let capture_failure = match capture.as_ref().map(|capture| capture.progress()) {
            Some(Ok(stats)) => {
                record.io_progress = Some(stats);
                None
            }
            Some(Err(error)) => Some(bounded_detail(error)),
            None => None,
        };
        let mut root_observed = false;
        let mut kernel_tree_empty = None;
        let mut members_empty = None;
        let mut heartbeat_applied = false;
        let mut hook = HookObservation::NotObserved;
        let mut cancellation_requested = None;
        loop {
            let decision = supervision_decision(
                now,
                SupervisionFacts {
                    stop: stop.as_ref(),
                    isolation_failure: isolation_failure.as_deref(),
                    capture_failure: capture_failure.as_deref(),
                    root_exited: record.root_exit.is_some(),
                    root_observed,
                    kernel_tree_empty,
                    members_empty,
                    heartbeat_applied,
                    last_saved_ms: last_saved,
                    hook: &hook,
                    cancellation_requested,
                    deadline_ms: request.deadline_unix_ms,
                    stop_grace_ms: request.stop_grace_ms,
                },
            );
            stop = decision.stop;
            match decision.action {
                SupervisionAction::ObserveRoot => {
                    if let Some(status) = child.try_wait()? {
                        record.root_exit = Some(ProcessExit {
                            exit_code: status.code(),
                            signal: status.signal(),
                        });
                    }
                    root_observed = true;
                }
                SupervisionAction::ObserveKernelTree => {
                    let reaped = platform::reap_adopted(record.tree_scope.as_ref())?;
                    descendant_failure |= reaped.failed;
                    kernel_tree_empty = Some(reaped.none_remaining);
                }
                SupervisionAction::ObserveMembers => {
                    let members = platform::descendants(std::process::id(), store.node_ref())?;
                    record.observed_members = members.iter().take(256).cloned().collect();
                    members_empty = Some(members.is_empty());
                }
                SupervisionAction::CompleteTree => {
                    if let Some(capture) = capture.take() {
                        match capture.finish() {
                            Ok(stats) => record.io_progress = Some(stats),
                            Err(error) => {
                                let detail = bounded_detail(error);
                                record
                                    .io_progress
                                    .get_or_insert_with(Default::default)
                                    .capture_error = Some(detail.clone());
                                stop = Some(capture_failure_stop(stop, now, detail));
                            }
                        }
                    }
                    if let Some(observation) = isolated_launch.take() {
                        // bwrap's own status conflates signals with exit 128+n. Only a
                        // positive private helper message supplies the program result.
                        record.root_exit = None;
                        match observation.finish() {
                            Ok(super::super::native_spawn::Result::TimedOut) if stop.is_none() => {
                                stop = Some((
                                    CompletionReason::TimedOut,
                                    now,
                                    "absolute deadline reached before isolated command spawn"
                                        .into(),
                                ));
                            }
                            Ok(super::super::native_spawn::Result::Completed(
                                status,
                                child_failed,
                            )) => {
                                record.root_exit = Some(status);
                                descendant_failure |= child_failed;
                            }
                            Ok(super::super::native_spawn::Result::SpawnFailed(errno))
                                if stop.is_none() =>
                            {
                                let detail = errno.map_or_else(
                                    || "isolated program could not be started".into(),
                                    |errno| {
                                        format!(
                                            "isolated program could not be started: {}",
                                            io::Error::from_raw_os_error(errno)
                                        )
                                    },
                                );
                                stop = Some((CompletionReason::LaunchFailed, now, detail));
                            }
                            Err(error) if stop.is_none() => {
                                // Lost handoff may follow an external effect. Preserve
                                // uncertainty, rather than claiming that spawn failed.
                                stop = Some((
                                    CompletionReason::ObservationLost,
                                    now,
                                    bounded_detail(error),
                                ));
                            }
                            _ => (),
                        }
                    }
                    let (reason, detail) = match &stop {
                        Some((reason, _, detail)) => (*reason, Some(detail.clone())),
                        None => (CompletionReason::Exited, None),
                    };
                    finish(
                        store,
                        &mut record,
                        hooks,
                        reason,
                        true,
                        descendant_failure,
                        detail,
                    )?;
                    return Ok(WorkerOutcome::Completed);
                }
                SupervisionAction::RecordHeartbeat { persist } => {
                    record.heartbeat_at_unix_ms = Some(now);
                    if persist {
                        store.save_record(&record)?;
                        last_saved = now;
                    }
                    heartbeat_applied = true;
                }
                SupervisionAction::ObserveHook => {
                    hook = match hooks.tick(&record) {
                        Ok(()) => HookObservation::Passed,
                        Err(error) => HookObservation::Failed {
                            reason: super::super::scratch::hook_failure_reason(&error),
                            detail: bounded_detail(error),
                        },
                    };
                }
                SupervisionAction::ObserveCancellation => {
                    cancellation_requested =
                        Some(store.cancellation_requested(&record.execution_ref)?);
                }
                SupervisionAction::Signal(signal) => {
                    let (reason, _, detail) =
                        stop.as_ref().expect("a signal decision has a stop reason");
                    record.observation_detail = Some(format!("{reason:?}: {detail}"));
                    let signal = signal.as_os_signal();
                    if let Err(error) =
                        platform::signal_tree(std::process::id(), store.node_ref(), signal)
                    {
                        record.observation_detail = Some(format!(
                            "{reason:?}; stop not confirmed: {}",
                            bounded_detail(error)
                        ));
                    }
                    break;
                }
                SupervisionAction::Continue => break,
            }
        }
        thread::sleep(Duration::from_millis(200));
    }
}
