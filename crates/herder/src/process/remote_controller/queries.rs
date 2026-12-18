use super::*;

pub(crate) fn confirmed_live(store: &ExecutionStore, record: &ExecutionRecord) -> io::Result<bool> {
    let state = match load_state(store, record) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    Ok(state.observation.is_some_and(|o| {
        o.response.observation.snapshot.confirmed_live
            && o.round_trip_ms <= MAX_LIVE_PROOF_AGE.as_millis() as u64
            && unix_millis().is_ok_and(|now| {
                now >= o.request_started_at_unix_ms && now - o.request_started_at_unix_ms <= 5_000
            })
    }))
}
pub fn remote_terminal_observed_at(
    record: &ExecutionRecord,
    dir: &Path,
) -> io::Result<Option<u64>> {
    if !matches!(record.request, ExecutionRequest::RemoteStart(_)) {
        return Ok(None);
    }
    let state: ControlState = read_json(&dir.join("remote-control.json"))?;
    if state.controller_node_ref != record.node_ref
        || state.controller_payload_hash != record.payload_hash
        || state.execution_ref != record.execution_ref
    {
        return Err(invalid("remote_controller_identity_mismatch"));
    }
    let observation = state
        .observation
        .ok_or_else(|| invalid("remote_terminal_evidence_missing"))?;
    observation
        .response
        .verify(&observation.request, record, state.handle.as_ref())?;
    if observation.response.observation.snapshot.record.receipt != record.receipt {
        return Err(invalid("remote_terminal_receipt_mismatch"));
    }
    state
        .terminal_observed_at_unix_ms
        .map(Some)
        .ok_or_else(|| invalid("remote_terminal_evidence_missing"))
}
pub fn remote_source_evidence(
    store: &ExecutionStore,
    record: &ExecutionRecord,
) -> io::Result<Option<serde_json::Value>> {
    match load_state(store, record) {
        Ok(state) => Ok(state.observation.map(|o| {
            serde_json::json!({
            "remote_handle":o.response.observation.handle,
            "controller_node":record.node_ref,"executor_node":record.executor_node_ref(),
            "remote_source":o.response.observation.source,
            "received_at_unix_ms":o.received_at_unix_ms})
        })),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
