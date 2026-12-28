use super::*;

pub(super) fn capture_failure_stop(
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

pub(super) fn watch_existing(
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
