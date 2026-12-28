use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VerifiedObservation {
    pub(super) request: RemoteRequest,
    pub(super) response: RemoteResponse,
    pub(super) received_at_unix_ms: u64,
    pub(super) request_started_at_unix_ms: u64,
    pub(super) round_trip_ms: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ControlState {
    pub(super) version: u8,
    pub(super) controller_node_ref: String,
    pub(super) execution_ref: String,
    pub(super) controller_payload_hash: String,
    pub(super) handle: Option<RemoteHandle>,
    /// Saved before the only start RPC. Reconnect can never reset this bit.
    pub(super) start_dispatched: bool,
    pub(super) start_permit: Option<StartPermit>,
    pub(super) observation: Option<VerifiedObservation>,
    pub(super) terminal_observed_at_unix_ms: Option<u64>,
}
pub(super) fn load_state(
    store: &ExecutionStore,
    record: &ExecutionRecord,
) -> io::Result<ControlState> {
    let state: ControlState = read_json(
        &store
            .execution_directory(&record.execution_ref)?
            .join("remote-control.json"),
    )?;
    if state.version != 1
        || state.controller_node_ref != record.node_ref
        || state.execution_ref != record.execution_ref
        || state.controller_payload_hash != record.payload_hash
        || state.start_dispatched != state.start_permit.is_some()
    {
        return Err(invalid("remote_controller_identity_mismatch"));
    }
    if let Some(observed) = &state.observation {
        observed
            .response
            .verify(&observed.request, record, state.handle.as_ref())?;
    }
    Ok(state)
}
pub(super) fn save_state(
    store: &ExecutionStore,
    record: &ExecutionRecord,
    state: &ControlState,
) -> io::Result<()> {
    atomic_json(
        &store
            .execution_directory(&record.execution_ref)?
            .join("remote-control.json"),
        state,
    )
}
pub(super) fn request(
    record: &ExecutionRecord,
    operation: RemoteAction,
) -> io::Result<RemoteRequest> {
    let ExecutionRequest::RemoteStart(spec) = &record.request else {
        return Err(invalid("remote_controller_request_mismatch"));
    };
    Ok(RemoteRequest {
        version: REMOTE_VERSION,
        request_id: random_id()?,
        controller_node_ref: record.node_ref.clone(),
        executor_node_ref: spec.executor.node_ref.clone(),
        executor_ref: spec.executor.executor_ref.clone(),
        operation,
    })
}
pub(super) fn observe(
    transport: &mut dyn RemoteTransport,
    store: &ExecutionStore,
    record: &ExecutionRecord,
    state: &mut ControlState,
    operation: RemoteAction,
) -> io::Result<RemoteObservation> {
    let ExecutionRequest::RemoteStart(spec) = &record.request else {
        return Err(invalid("remote_controller_request_mismatch"));
    };
    let request = request(record, operation)?;
    let request_started_at_unix_ms = unix_millis()?;
    let sent = Instant::now();
    let response = transport.call(&spec.executor, &request)?;
    let elapsed = sent.elapsed();
    response.verify(&request, record, state.handle.as_ref())?;
    if response.observation.snapshot.confirmed_live && elapsed > MAX_LIVE_PROOF_AGE {
        return Err(invalid("remote_live_proof_too_old"));
    }
    if state.handle.is_none() {
        state.handle = Some(response.observation.handle.clone())
    }
    let observed = response.observation.clone();
    let now = unix_millis()?;
    state.observation = Some(VerifiedObservation {
        request,
        response,
        received_at_unix_ms: now,
        request_started_at_unix_ms,
        round_trip_ms: elapsed.as_millis().try_into().unwrap_or(u64::MAX),
    });
    if observed.snapshot.record.receipt.is_some() && state.terminal_observed_at_unix_ms.is_none() {
        state.terminal_observed_at_unix_ms = Some(now);
    }
    save_state(store, record, state)?;
    Ok(observed)
}
