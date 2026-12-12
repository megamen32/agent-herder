use super::{
    ExecutionStore, platform,
    storage::{lock, open_private},
    types::*,
    unix_millis,
};
use std::{
    fs::OpenOptions,
    io,
    os::{
        fd::AsRawFd,
        unix::{
            fs::OpenOptionsExt,
            process::{CommandExt, ExitStatusExt},
        },
    },
    process::{Command, Stdio},
    thread,
    time::Duration,
};

/// Hooks are implemented by Herder's resource/automation controller. The process
/// supervisor cannot acquire claims or deliver messages on its own.
pub trait ExecutionHooks {
    fn before_spawn(&mut self, _record: &ExecutionRecord) -> io::Result<()> {
        Ok(())
    }
    fn scratch_directory(&self) -> Option<&std::path::Path> {
        None
    }
    fn tick(&mut self, _record: &ExecutionRecord) -> io::Result<()> {
        Ok(())
    }
    /// Remaining permission for one remote spawn, based on the exact canonical
    /// claims. Generic observer hooks never grant a protected remote effect.
    fn launch_valid_for_ms(&mut self, _record: &ExecutionRecord) -> io::Result<u64> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "remote_launch_grant_unavailable",
        ))
    }
    /// The immutable completion receipt is already durable when this is called.
    /// This hook must be idempotent; failed finalization is persisted and retried.
    fn terminal(
        &mut self,
        _record: &ExecutionRecord,
        _receipt: &CompletionReceipt,
    ) -> io::Result<()> {
        Ok(())
    }
}
pub struct NoopHooks;
impl ExecutionHooks for NoopHooks {}

fn bounded_detail(value: impl ToString) -> String {
    value.to_string().chars().take(1200).collect()
}

pub fn run_worker(store: &ExecutionStore, execution_ref: &str) -> io::Result<WorkerOutcome> {
    run_worker_with_hooks(store, execution_ref, &mut NoopHooks)
}
pub fn run_worker_with_hooks(
    store: &ExecutionStore,
    execution_ref: &str,
    hooks: &mut dyn ExecutionHooks,
) -> io::Result<WorkerOutcome> {
    let directory = store.execution_directory(execution_ref)?;
    let Some(_worker_lock) = lock(&directory.join("worker.lock"), false)? else {
        return Ok(WorkerOutcome::AlreadyRunning);
    };
    let mut record = store.load_record(execution_ref)?;
    if record.receipt.is_some() {
        if record.finalization_pending {
            finalize_hooks(store, &mut record, hooks)?;
        }
        return Ok(WorkerOutcome::Completed);
    }
    if matches!(record.request, ExecutionRequest::RemoteStart(_)) {
        return super::remote_controller::run(store, record, hooks);
    }
    if record.state != ExecutionState::Prepared {
        // Starting was recorded before any OS spawn. Absence of a process receipt
        // cannot prove that the command never ran, so this boundary never replays.
        record.state = ExecutionState::Unknown;
        record.observation_detail = Some(
            "previous supervisor interrupted; reconcile original execution instead of replay"
                .into(),
        );
        store.save_record(&record)?;
        return Ok(WorkerOutcome::NoReplayUnknown);
    }
    record.worker = Some(platform::capture_process(
        std::process::id(),
        store.node_ref(),
    )?);
    let scope_result = platform::capture_owned_scope(execution_ref);
    record.tree_scope = scope_result.as_ref().ok().cloned().flatten();
    record.heartbeat_at_unix_ms = Some(unix_millis()?);
    record.state = ExecutionState::Starting;
    store.save_record(&record)?;
    if let Err(error) = hooks.before_spawn(&record) {
        let tree_complete = matches!(record.request, ExecutionRequest::Start(_));
        finish(
            store,
            &mut record,
            hooks,
            super::scratch::hook_failure_reason(&error),
            tree_complete,
            false,
            Some(bounded_detail(error)),
        )?;
        return Ok(WorkerOutcome::Completed);
    }
    if matches!(&record.request, ExecutionRequest::Start(r) if r.scratch.is_some())
        && hooks.scratch_directory().is_none()
    {
        finish(
            store,
            &mut record,
            hooks,
            CompletionReason::StorageDenied,
            true,
            false,
            Some("scratch request has no native storage admission".into()),
        )?;
        return Ok(WorkerOutcome::Completed);
    }
    if let Err(error) = scope_result {
        let tree_complete = matches!(record.request, ExecutionRequest::Start(_));
        finish(
            store,
            &mut record,
            hooks,
            CompletionReason::LaunchFailed,
            tree_complete,
            false,
            Some(bounded_detail(error)),
        )?;
        return Ok(WorkerOutcome::Completed);
    }
    match record.request.clone() {
        ExecutionRequest::Start(request) => supervise_command(store, record, request, hooks),
        ExecutionRequest::Attach(request) => watch_existing(store, record, request, hooks),
        ExecutionRequest::RemoteStart(_) => {
            Err(io::Error::other("remote controller routing mismatch"))
        }
    }
}

pub(crate) fn finalize_hooks(
    store: &ExecutionStore,
    record: &mut ExecutionRecord,
    hooks: &mut dyn ExecutionHooks,
) -> io::Result<()> {
    let receipt = record
        .receipt
        .as_ref()
        .ok_or_else(|| io::Error::other("missing completion receipt"))?
        .clone();
    let result = hooks.terminal(record, &receipt);
    record.finalization_pending = result.is_err();
    record.finalization_error = result.as_ref().err().map(bounded_detail);
    store.save_record(record)?;
    result
}
fn finish(
    store: &ExecutionStore,
    record: &mut ExecutionRecord,
    hooks: &mut dyn ExecutionHooks,
    reason: CompletionReason,
    tree_complete: bool,
    descendant_failure: bool,
    detail: Option<String>,
) -> io::Result<()> {
    let directory = store.execution_directory(&record.execution_ref)?;
    if matches!(&record.request, ExecutionRequest::Start(r) if r.scratch.is_some()) {
        // Retain results before making scratch eligible, including empty logs
        // for an admission denial. These paths are outside the scratch root.
        for name in ["stdout.log", "stderr.log"] {
            open_private(&directory.join(name), true, true)?.sync_all()?;
        }
    }
    let receipt = CompletionReceipt {
        execution_ref: record.execution_ref.clone(),
        node_ref: record.node_ref.clone(),
        reason,
        started_at_unix_ms: record.started_at_unix_ms,
        finished_at_unix_ms: unix_millis()?,
        exit_code: record.root_exit.as_ref().and_then(|v| v.exit_code),
        signal: record.root_exit.as_ref().and_then(|v| v.signal),
        descendant_failure,
        tree_complete,
        process_may_be_running: !tree_complete,
        evidence_source: if matches!(record.request, ExecutionRequest::Start(_)) {
            platform::completion_evidence().into()
        } else {
            "herder_exact_process_identity_observer".into()
        },
        stdout_path: directory.join("stdout.log"),
        stderr_path: directory.join("stderr.log"),
        detail,
        io_result: record.io_progress.clone(),
    };
    store.finish(record, receipt)?;
    if matches!(&record.request, ExecutionRequest::Start(request) if request.io.is_some()) {
        let _ = std::fs::remove_file(directory.join("input.json"));
    }
    finalize_hooks(store, record, hooks)
}

type SupervisionStop = (CompletionReason, u64, String);

#[derive(Debug)]
enum HookObservation {
    NotObserved,
    Passed,
    Failed {
        reason: CompletionReason,
        detail: String,
    },
}

#[derive(Clone, Copy)]
struct SupervisionFacts<'a> {
    stop: Option<&'a SupervisionStop>,
    isolation_failure: Option<&'a str>,
    capture_failure: Option<&'a str>,
    root_exited: bool,
    root_observed: bool,
    kernel_tree_empty: Option<bool>,
    members_empty: Option<bool>,
    heartbeat_applied: bool,
    last_saved_ms: u64,
    hook: &'a HookObservation,
    cancellation_requested: Option<bool>,
    deadline_ms: Option<u64>,
    stop_grace_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopSignal {
    Term,
    Kill,
}

impl StopSignal {
    const fn as_os_signal(self) -> libc::c_int {
        match self {
            Self::Term => libc::SIGTERM,
            Self::Kill => libc::SIGKILL,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SupervisionAction {
    ObserveRoot,
    ObserveKernelTree,
    ObserveMembers,
    CompleteTree,
    RecordHeartbeat { persist: bool },
    ObserveHook,
    ObserveCancellation,
    Signal(StopSignal),
    Continue,
}

#[derive(Debug, PartialEq, Eq)]
struct SupervisionDecision {
    stop: Option<SupervisionStop>,
    action: SupervisionAction,
}

/// Choose observations and stop actions from one cycle's data and fixed time.
fn supervision_decision(now_ms: u64, facts: SupervisionFacts<'_>) -> SupervisionDecision {
    let mut stop = facts.stop.cloned().or_else(|| {
        facts
            .isolation_failure
            .or(facts.capture_failure)
            .map(|detail| (CompletionReason::ObservationLost, now_ms, detail.to_owned()))
    });
    let observation = if !facts.root_exited && !facts.root_observed {
        Some(SupervisionAction::ObserveRoot)
    } else if facts.root_exited && facts.kernel_tree_empty.is_none() {
        Some(SupervisionAction::ObserveKernelTree)
    } else if facts.members_empty.is_none() {
        Some(SupervisionAction::ObserveMembers)
    } else {
        None
    };
    if let Some(action) = observation {
        return SupervisionDecision { stop, action };
    }
    // Completion proof wins before any fresh heartbeat, hook, cancel or deadline.
    if facts.root_exited
        && facts.kernel_tree_empty == Some(true)
        && facts.members_empty == Some(true)
    {
        return SupervisionDecision {
            stop,
            action: SupervisionAction::CompleteTree,
        };
    }
    if !facts.heartbeat_applied {
        return SupervisionDecision {
            stop,
            action: SupervisionAction::RecordHeartbeat {
                persist: now_ms.saturating_sub(facts.last_saved_ms) >= 500,
            },
        };
    }
    if stop.is_none() {
        match facts.hook {
            HookObservation::NotObserved => {
                return SupervisionDecision {
                    stop,
                    action: SupervisionAction::ObserveHook,
                };
            }
            HookObservation::Passed => {}
            HookObservation::Failed { reason, detail } => {
                stop = Some((*reason, now_ms, detail.clone()));
            }
        }
    }
    if stop.is_none() {
        match facts.cancellation_requested {
            None => {
                return SupervisionDecision {
                    stop,
                    action: SupervisionAction::ObserveCancellation,
                };
            }
            Some(true) => {
                stop = Some((
                    CompletionReason::Cancelled,
                    now_ms,
                    "execution cancellation requested".into(),
                ));
            }
            Some(false) if facts.deadline_ms.is_some_and(|deadline| now_ms >= deadline) => {
                stop = Some((
                    CompletionReason::TimedOut,
                    now_ms,
                    "absolute execution deadline reached".into(),
                ));
            }
            Some(false) => {}
        }
    }
    let action = match &stop {
        Some((_, since, _)) if now_ms.saturating_sub(*since) >= facts.stop_grace_ms => {
            SupervisionAction::Signal(StopSignal::Kill)
        }
        Some(_) => SupervisionAction::Signal(StopSignal::Term),
        None => SupervisionAction::Continue,
    };
    SupervisionDecision { stop, action }
}

fn supervise_command(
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
    if let Err(error) = super::remote_deadline::admit(store, &record) {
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
    let remote_permit = super::remote_deadline::spawn_cutoff(store, &record)?;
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
            .map(|options| super::native_io::load_input(&directory, options))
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
                let (command, observation) = super::isolation::command_observed(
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
                    && super::remote_deadline::boot_millis()? >= cutoff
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
            match super::native_io::Capture::attach(&mut child, stdout, stderr, options) {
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
                            Ok(super::native_spawn::Result::TimedOut) if stop.is_none() => {
                                stop = Some((
                                    CompletionReason::TimedOut,
                                    now,
                                    "absolute deadline reached before isolated command spawn"
                                        .into(),
                                ));
                            }
                            Ok(super::native_spawn::Result::Completed(status, child_failed)) => {
                                record.root_exit = Some(status);
                                descendant_failure |= child_failed;
                            }
                            Ok(super::native_spawn::Result::SpawnFailed(errno))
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
                            reason: super::scratch::hook_failure_reason(&error),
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

fn capture_failure_stop(
    previous: Option<(CompletionReason, u64, String)>,
    now: u64,
    detail: String,
) -> (CompletionReason, u64, String) {
    match previous {
        Some((reason, started, previous)) => (
            reason,
            started,
            format!("{previous}; output capture failed: {detail}"),
        ),
        None => (CompletionReason::ObservationLost, now, detail),
    }
}

fn watch_existing(
    store: &ExecutionStore,
    mut record: ExecutionRecord,
    request: AttachRequest,
    hooks: &mut dyn ExecutionHooks,
) -> io::Result<WorkerOutcome> {
    record.process = Some(request.process.clone());
    record.started_at_unix_ms = Some(unix_millis()?);
    record.state = ExecutionState::Running;
    record.observed_members = vec![request.process.clone()];
    loop {
        let now = unix_millis()?;
        let observation = platform::observe_process(&request.process);
        if observation != ProcessObservation::Alive {
            let detail = match observation {
                ProcessObservation::Gone => {
                    "attached process identity disappeared; no exit receipt was available and descendants are unproven"
                }
                _ => "attached process identity could not be observed",
            };
            finish(
                store,
                &mut record,
                hooks,
                CompletionReason::ObservationLost,
                false,
                false,
                Some(detail.into()),
            )?;
            return Ok(WorkerOutcome::Completed);
        }
        record.heartbeat_at_unix_ms = Some(now);
        store.save_record(&record)?;
        if let Err(error) = hooks.tick(&record) {
            finish(
                store,
                &mut record,
                hooks,
                CompletionReason::LeaseLost,
                false,
                false,
                Some(bounded_detail(error)),
            )?;
            return Ok(WorkerOutcome::Completed);
        }
        if request.deadline_unix_ms.is_some_and(|v| now >= v) {
            finish(
                store,
                &mut record,
                hooks,
                CompletionReason::TimedOut,
                false,
                false,
                Some("observer deadline reached; attached process was not killed".into()),
            )?;
            return Ok(WorkerOutcome::Completed);
        }
        thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod capture_decision_tests {
    use super::*;

    #[test]
    fn stop_signal_os_mapping_table() {
        for (signal, expected) in [
            (StopSignal::Term, libc::SIGTERM),
            (StopSignal::Kill, libc::SIGKILL),
        ] {
            assert_eq!(signal.as_os_signal(), expected, "{signal:?}");
        }
    }

    #[test]
    fn supervision_decision_table() {
        use SupervisionAction::*;
        let passed = HookObservation::Passed;
        let unobserved = HookObservation::NotObserved;
        let failed = HookObservation::Failed {
            reason: CompletionReason::StoragePressure,
            detail: "disk floor".into(),
        };
        let previous = (CompletionReason::Cancelled, 1_000, "previous stop".into());
        let steady = SupervisionFacts {
            stop: None,
            isolation_failure: None,
            capture_failure: None,
            root_exited: false,
            root_observed: true,
            kernel_tree_empty: None,
            members_empty: Some(false),
            heartbeat_applied: true,
            last_saved_ms: 1_000,
            hook: &passed,
            cancellation_requested: Some(false),
            deadline_ms: None,
            stop_grace_ms: 100,
        };
        let expected = |action, stop| SupervisionDecision { action, stop };
        let stopped = |reason, since, detail: &str| Some((reason, since, detail.to_owned()));
        let mut cases = vec![
            (
                "observe a running root before its tree",
                1_000,
                SupervisionFacts {
                    root_observed: false,
                    members_empty: None,
                    heartbeat_applied: false,
                    hook: &unobserved,
                    cancellation_requested: None,
                    ..steady
                },
                expected(ObserveRoot, None),
            ),
            (
                "known root exit needs a kernel proof",
                1_000,
                SupervisionFacts {
                    root_exited: true,
                    root_observed: false,
                    members_empty: None,
                    ..steady
                },
                expected(ObserveKernelTree, None),
            ),
            (
                "live root still requires descendant observation",
                1_000,
                SupervisionFacts {
                    members_empty: None,
                    ..steady
                },
                expected(ObserveMembers, None),
            ),
            (
                "members follow the kernel observation",
                1_000,
                SupervisionFacts {
                    root_exited: true,
                    kernel_tree_empty: Some(false),
                    members_empty: None,
                    ..steady
                },
                expected(ObserveMembers, None),
            ),
            (
                "empty enumeration alone is not completion",
                1_000,
                SupervisionFacts {
                    root_exited: true,
                    kernel_tree_empty: Some(false),
                    members_empty: Some(true),
                    ..steady
                },
                expected(Continue, None),
            ),
            (
                "kernel proof does not hide an observed member",
                1_000,
                SupervisionFacts {
                    root_exited: true,
                    kernel_tree_empty: Some(true),
                    ..steady
                },
                expected(Continue, None),
            ),
            (
                "completion still requires root exit",
                1_000,
                SupervisionFacts {
                    kernel_tree_empty: Some(true),
                    members_empty: Some(true),
                    ..steady
                },
                expected(Continue, None),
            ),
            (
                "completion precedes fresh hook cancel and deadline",
                1_000,
                SupervisionFacts {
                    root_exited: true,
                    kernel_tree_empty: Some(true),
                    members_empty: Some(true),
                    heartbeat_applied: false,
                    hook: &unobserved,
                    cancellation_requested: None,
                    deadline_ms: Some(0),
                    ..steady
                },
                expected(CompleteTree, None),
            ),
            (
                "completion preserves an existing stop",
                1_000,
                SupervisionFacts {
                    stop: Some(&previous),
                    root_exited: true,
                    kernel_tree_empty: Some(true),
                    members_empty: Some(true),
                    ..steady
                },
                expected(CompleteTree, Some(previous.clone())),
            ),
            (
                "existing stop wins over every later cause",
                1_050,
                SupervisionFacts {
                    stop: Some(&previous),
                    isolation_failure: Some("isolation"),
                    capture_failure: Some("capture"),
                    hook: &failed,
                    cancellation_requested: Some(true),
                    deadline_ms: Some(0),
                    ..steady
                },
                expected(Signal(StopSignal::Term), Some(previous.clone())),
            ),
            (
                "isolation error precedes capture error",
                1_000,
                SupervisionFacts {
                    isolation_failure: Some("isolation"),
                    capture_failure: Some("capture"),
                    ..steady
                },
                expected(
                    Signal(StopSignal::Term),
                    stopped(CompletionReason::ObservationLost, 1_000, "isolation"),
                ),
            ),
            (
                "capture failure precedes hook failure",
                1_000,
                SupervisionFacts {
                    capture_failure: Some("capture"),
                    hook: &failed,
                    ..steady
                },
                expected(
                    Signal(StopSignal::Term),
                    stopped(CompletionReason::ObservationLost, 1_000, "capture"),
                ),
            ),
            (
                "capture failure is observation lost",
                1_000,
                SupervisionFacts {
                    capture_failure: Some("capture"),
                    ..steady
                },
                expected(
                    Signal(StopSignal::Term),
                    stopped(CompletionReason::ObservationLost, 1_000, "capture"),
                ),
            ),
            (
                "hook is observed before cancellation",
                1_000,
                SupervisionFacts {
                    hook: &unobserved,
                    cancellation_requested: None,
                    deadline_ms: Some(0),
                    ..steady
                },
                expected(ObserveHook, None),
            ),
            (
                "typed hook reason is retained before cancellation",
                1_000,
                SupervisionFacts {
                    hook: &failed,
                    cancellation_requested: Some(true),
                    ..steady
                },
                expected(
                    Signal(StopSignal::Term),
                    stopped(CompletionReason::StoragePressure, 1_000, "disk floor"),
                ),
            ),
            (
                "hook error precedes deadline",
                1_000,
                SupervisionFacts {
                    hook: &failed,
                    deadline_ms: Some(0),
                    ..steady
                },
                expected(
                    Signal(StopSignal::Term),
                    stopped(CompletionReason::StoragePressure, 1_000, "disk floor"),
                ),
            ),
            (
                "cancellation is read even at an expired deadline",
                1_000,
                SupervisionFacts {
                    cancellation_requested: None,
                    deadline_ms: Some(0),
                    ..steady
                },
                expected(ObserveCancellation, None),
            ),
            (
                "cancellation precedes deadline",
                1_000,
                SupervisionFacts {
                    cancellation_requested: Some(true),
                    deadline_ms: Some(0),
                    ..steady
                },
                expected(
                    Signal(StopSignal::Term),
                    stopped(
                        CompletionReason::Cancelled,
                        1_000,
                        "execution cancellation requested",
                    ),
                ),
            ),
            (
                "no stop continues supervision",
                1_000,
                steady,
                expected(Continue, None),
            ),
            (
                "completion retains the first observation failure",
                1_000,
                SupervisionFacts {
                    root_exited: true,
                    kernel_tree_empty: Some(true),
                    members_empty: Some(true),
                    isolation_failure: Some("isolation"),
                    ..steady
                },
                expected(
                    CompleteTree,
                    stopped(CompletionReason::ObservationLost, 1_000, "isolation"),
                ),
            ),
            (
                "stopping still applies heartbeat before signaling",
                1_000,
                SupervisionFacts {
                    stop: Some(&previous),
                    heartbeat_applied: false,
                    last_saved_ms: 0,
                    ..steady
                },
                expected(RecordHeartbeat { persist: true }, Some(previous.clone())),
            ),
            (
                "observation failure still observes root before signaling",
                1_000,
                SupervisionFacts {
                    isolation_failure: Some("isolation"),
                    root_observed: false,
                    members_empty: None,
                    ..steady
                },
                expected(
                    ObserveRoot,
                    stopped(CompletionReason::ObservationLost, 1_000, "isolation"),
                ),
            ),
            (
                "an existing stop still obtains the kernel proof",
                1_000,
                SupervisionFacts {
                    stop: Some(&previous),
                    root_exited: true,
                    ..steady
                },
                expected(ObserveKernelTree, Some(previous.clone())),
            ),
        ];
        for (name, now, persist) in [
            ("heartbeat before boundary", 1_499, false),
            ("heartbeat at boundary", 1_500, true),
            ("heartbeat after boundary", 1_501, true),
        ] {
            cases.push((
                name,
                now,
                SupervisionFacts {
                    heartbeat_applied: false,
                    ..steady
                },
                expected(RecordHeartbeat { persist }, None),
            ));
        }
        for (name, now, signal) in [
            ("before grace sends term", 1_099, StopSignal::Term),
            ("at grace sends kill", 1_100, StopSignal::Kill),
            ("after grace sends kill", 1_101, StopSignal::Kill),
        ] {
            cases.push((
                name,
                now,
                SupervisionFacts {
                    stop: Some(&previous),
                    ..steady
                },
                expected(Signal(signal), Some(previous.clone())),
            ));
        }
        cases.push((
            "zero grace kills immediately",
            1_000,
            SupervisionFacts {
                stop: Some(&previous),
                stop_grace_ms: 0,
                ..steady
            },
            expected(Signal(StopSignal::Kill), Some(previous.clone())),
        ));
        cases.push((
            "clock rollback saturates grace elapsed time",
            900,
            SupervisionFacts {
                stop: Some(&previous),
                ..steady
            },
            expected(Signal(StopSignal::Term), Some(previous.clone())),
        ));
        for (name, now, expired) in [
            ("before deadline continues", 999, false),
            ("at deadline stops", 1_000, true),
            ("after deadline stops", 1_001, true),
        ] {
            cases.push((
                name,
                now,
                SupervisionFacts {
                    deadline_ms: Some(1_000),
                    ..steady
                },
                if expired {
                    expected(
                        Signal(StopSignal::Term),
                        stopped(
                            CompletionReason::TimedOut,
                            now,
                            "absolute execution deadline reached",
                        ),
                    )
                } else {
                    expected(Continue, None)
                },
            ));
        }
        for (name, now, facts, expected) in cases {
            assert_eq!(supervision_decision(now, facts), expected, "{name}");
        }
    }

    #[test]
    fn native_capture_failure_preserves_a_confirmed_stop_reason() {
        for reason in [
            CompletionReason::TimedOut,
            CompletionReason::Cancelled,
            CompletionReason::LeaseLost,
        ] {
            let result = capture_failure_stop(
                Some((reason, 10, "stop proven".into())),
                20,
                "sync failed".into(),
            );
            assert_eq!((result.0, result.1), (reason, 10));
            assert!(result.2.contains("sync failed"));
        }
        assert_eq!(
            capture_failure_stop(None, 20, "sync failed".into()).0,
            CompletionReason::ObservationLost
        );
    }
}
