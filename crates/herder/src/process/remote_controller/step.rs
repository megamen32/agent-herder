use super::*;

pub(crate) fn run(
    store: &ExecutionStore,
    mut record: ExecutionRecord,
    hooks: &mut dyn ExecutionHooks,
) -> io::Result<WorkerOutcome> {
    let mut transport = FleetBridge;
    let can_start = record.state == ExecutionState::Prepared;
    let mut state = match load_state(store, &record) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound && can_start => ControlState {
            version: 1,
            controller_node_ref: record.node_ref.clone(),
            execution_ref: record.execution_ref.clone(),
            controller_payload_hash: record.payload_hash.clone(),
            handle: None,
            start_dispatched: false,
            start_permit: None,
            observation: None,
            terminal_observed_at_unix_ms: None,
        },
        Err(e) => return Err(e),
    };
    save_state(store, &record, &state)?;
    record.worker = Some(capture_process(std::process::id(), store.node_ref())?);
    record.state = ExecutionState::Starting;
    record.heartbeat_at_unix_ms = None;
    // A remote PID is never placed into the controller's local process fields.
    record.process = None;
    record.tree_scope = None;
    record.observed_members.clear();
    store.save_record(&record)?;
    loop {
        match tick(
            store,
            &mut record,
            &mut state,
            hooks,
            &mut transport,
            can_start,
        ) {
            Ok(true) => return Ok(WorkerOutcome::Completed),
            Ok(false) => (),
            Err(_) => {
                // Network loss is neither termination nor permission to renew.
                record.state = ExecutionState::Unknown;
                record.heartbeat_at_unix_ms = None;
                record.observation_detail=Some("remote observation unavailable; no renewal or start replay; durable occupancy retained".into());
                store.save_record(&record)?;
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

pub(super) fn tick(
    store: &ExecutionStore,
    record: &mut ExecutionRecord,
    state: &mut ControlState,
    hooks: &mut dyn ExecutionHooks,
    transport: &mut dyn RemoteTransport,
    can_start: bool,
) -> io::Result<bool> {
    let mut observation = None;
    let mut decision = remote_tick_decision(RemoteTickFacts::Poll {
        record,
        handle: state.handle.as_ref(),
    });
    loop {
        decision = match decision {
            RemoteTickDecision::Observe(operation) => {
                observation = Some(observe(transport, store, record, state, operation)?);
                remote_tick_decision(RemoteTickFacts::Observed {
                    observed: observation.as_ref().expect("observation just collected"),
                    handle: state.handle.as_ref(),
                })
            }
            RemoteTickDecision::ReadCancellation => {
                let requested = store.cancellation_requested(&record.execution_ref)?;
                remote_tick_decision(RemoteTickFacts::Cancellation {
                    observed: observation.as_ref().expect("observed before cancellation"),
                    handle: state.handle.as_ref().expect("decision verified handle"),
                    requested,
                    can_start,
                    start_dispatched: state.start_dispatched,
                })
            }
            RemoteTickDecision::Authorize => {
                let admitted = hooks.before_spawn(record).is_ok();
                remote_tick_decision(RemoteTickFacts::Authorization {
                    handle: state.handle.as_ref().expect("decision verified handle"),
                    admitted,
                })
            }
            RemoteTickDecision::ReadPermitValidity => {
                let valid_for_ms = hooks.launch_valid_for_ms(record)?;
                remote_tick_decision(RemoteTickFacts::Permit {
                    observed: observation.as_ref().expect("observed before authorization"),
                    handle: state.handle.as_ref().expect("decision verified handle"),
                    valid_for_ms,
                })
            }
            RemoteTickDecision::Renew => {
                let admitted = hooks.tick(record).is_ok();
                remote_tick_decision(RemoteTickFacts::Renewal {
                    handle: state.handle.as_ref().expect("decision verified handle"),
                    admitted,
                })
            }
            RemoteTickDecision::Cancel {
                handle,
                persist_request,
                authorization_denied,
            } => {
                if persist_request {
                    store.cancel(&record.execution_ref)?;
                }
                observation = Some(observe(
                    transport,
                    store,
                    record,
                    state,
                    RemoteAction::Cancel { handle },
                )?);
                remote_tick_decision(RemoteTickFacts::Applied {
                    observed: observation.as_ref().expect("cancel observation collected"),
                    authorization_denied,
                })
            }
            RemoteTickDecision::Start { handle, permit } => {
                state.start_dispatched = true;
                state.start_permit = Some(permit.clone());
                save_state(store, record, state)?;
                // Persist before the only Start RPC: an uncertain response cannot replay it.
                observation = Some(observe(
                    transport,
                    store,
                    record,
                    state,
                    RemoteAction::Start { handle, permit },
                )?);
                remote_tick_decision(RemoteTickFacts::Applied {
                    observed: observation.as_ref().expect("start observation collected"),
                    authorization_denied: false,
                })
            }
            RemoteTickDecision::ReadClock => {
                // Preserve the record update order even if sampling the clock fails.
                record.started_at_unix_ms = observation
                    .as_ref()
                    .expect("live observation collected")
                    .snapshot
                    .record
                    .started_at_unix_ms;
                record.state = ExecutionState::Running;
                let now_ms = unix_millis()?;
                remote_tick_decision(RemoteTickFacts::Clock {
                    observed: observation.as_ref().expect("live observation collected"),
                    now_ms,
                })
            }
            RemoteTickDecision::Finish(receipt) => {
                store.finish(record, receipt)?;
                super::worker::finalize_hooks(store, record, hooks)?;
                return Ok(true);
            }
            RemoteTickDecision::Persist {
                started_at_unix_ms,
                state: execution_state,
                heartbeat_at_unix_ms,
                detail,
            } => {
                record.started_at_unix_ms = started_at_unix_ms;
                record.state = execution_state;
                record.heartbeat_at_unix_ms = heartbeat_at_unix_ms;
                record.observation_detail = Some(detail.into());
                store.save_record(record)?;
                return Ok(false);
            }
            RemoteTickDecision::Refuse(error) => return Err(error),
        };
    }
}
