use super::*;

pub(super) fn bounded_detail(value: impl ToString) -> String {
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
        return super::super::remote_controller::run(store, record, hooks);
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
            super::super::scratch::hook_failure_reason(&error),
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
pub(super) fn finish(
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
