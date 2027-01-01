//! One bounded replacement for a call that has not reached the runner.
//! Prior ambiguous mutations still require reconciliation; owner-managed
//! writer leases must be reacquired by the owner, not from stale config.
use super::*;
use crate::adapters::ahap_contract::may_retry;

fn is_write(method: &str) -> bool {
    !safe_read(method) && !matches!(method, "initialize" | "init")
}
fn may_replace(state_closed: bool, timeout_reaped: bool, write_restart_safe: bool, owner_managed: bool, attempted: bool, method: &str) -> bool {
    !owner_managed && !attempted &&
        (decide::should_restart(state_closed, timeout_reaped, method) ||
        ((state_closed || timeout_reaped) && write_restart_safe && is_write(method)))
}
fn retry_after(error: &AhapError, closed: bool, write_restart_safe: bool, attempted: bool, owner_managed: bool, method: &str) -> bool {
    matches!(error, AhapError::BeforeSend) && closed && write_restart_safe &&
        !attempted && !owner_managed && is_write(method)
}
fn startup_reason(error: &AhapError) -> String {
    match error {
        AhapError::Initialization { phase, cause } => {
            let stage = if *phase == "initialize" { "initialize" } else { "init" };
            format!("{stage} handshake failed: {}", startup_reason(cause))
        }
        AhapError::InvalidConfig => "invalid startup configuration or exhausted deadline".into(),
        AhapError::BeforeSend => "runner could not start or write handshake".into(),
        AhapError::VersionMismatch(message) => (*message).into(),
        AhapError::Protocol => "runner capabilities or protocol changed".into(),
        AhapError::OutcomeUnknown => "connection lost or handshake outcome unknown".into(),
        AhapError::Remote | AhapError::NotSubmitted(_) => "runner rejected handshake".into(),
        _ => "runner unavailable".into(),
    }
}
fn closed_write_reason(owner_managed: bool) -> AhapError {
    AhapError::NotSubmitted(if owner_managed {
        "AHAP runner closed; owner must reacquire writer lease before restarting".into()
    } else {
        "AHAP replacement runner closed before request could be sent".into()
    })
}
impl State {
    pub(super) fn close_before_send(&mut self) {
        self.transport_closed = true;
        self.write_restart_safe = true;
        self.poison();
    }
    pub(super) fn close_after_send(&mut self, method: &str) {
        self.transport_closed = true;
        self.write_restart_safe = may_retry(method);
        self.poison();
    }
}
impl AhapClient {
    fn replace_state(&self, state: &mut State, deadline: Instant) -> Result<(), AhapError> {
        // The dead runner's flags stay until the new one is in: a start that fails leaves the next call free to try again.
        // The runner in place now: a swap may have changed it since this client was opened.
        let live = self.live();
        let remaining=deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero(){return Err(AhapError::InvalidConfig);}
        let replacement = Self::open_inner(live.config.clone(),false,Some(remaining),None,
            live.allow_owner_question_events)?;
        if *replacement.capabilities() != *live.capabilities { return Err(AhapError::Protocol); }
        *state = replacement.state.into_inner().map_err(|_| AhapError::Unavailable)?.ok_or(AhapError::Unavailable)?;
        self.publish(Live { side: state.side.clone(), listed: Arc::default(), ..(*live).clone() });
        Ok(())
    }
    pub(super) fn call_checked_out(&self, state: &mut State, method: &str, params: Value, deadline: Instant, budget: &call_budget::CallBudget, bounded_list: bool) -> Result<Value, AhapError> {
        let mut attempted = false;
        loop {
            // Only clean EOF from the reader pump is used before writing anything.
            // Do not reap here: poison must retain the reserved process-group ID.
            let concurrent_list = bounded_list && self.live().concurrent_reads;
            if state.usable && (is_write(method) || concurrent_list) && state.eof.load(Ordering::Acquire) {
                state.close_before_send();
            }
            if !state.usable {
                if !may_replace(state.transport_closed, state.timeout_reaped, state.write_restart_safe, self.owner_managed, attempted, method) {
                    return Err(if state.transport_closed && state.write_restart_safe && is_write(method) {
                        closed_write_reason(self.owner_managed)
                    } else { AhapError::Unavailable });
                }
                attempted = true;
                self.replace_state(state, deadline).map_err(|error| if is_write(method) {
                    AhapError::NotSubmitted(format!("AHAP runner restart failed before request: {}", startup_reason(&error)))
                } else { error })?;
            }
            if state.init_pending {
                let result = rpc(state, "init", json!({}), deadline.saturating_duration_since(Instant::now()), &self.harness);
                if let Err(cause) = result {
                    state.poison();
                    if retry_after(&cause, state.transport_closed, state.write_restart_safe, attempted, self.owner_managed, method) { continue; }
                    crate::application::log_queue::line(format!("ahap: runner given up instance={} stage=init reason={}", self.instance_id, startup_reason(&cause)));
                    return Err(AhapError::Initialization { phase: "init", cause: Box::new(cause) });
                }
                state.init_pending = false;
                if method == "init" { return result; }
            }
            // Only a provably unsent operation can reach another iteration.
            // Creation gets its own actual RPC budget; ordinary methods
            // still share the original queue/preflight/RPC deadline.
            let timeout = budget.rpc_timeout(deadline.saturating_duration_since(Instant::now()));
            let timeout = if method == "createSession" && self.capabilities()["createFromSession"] == true {
                timeout.max(Duration::from_secs(240))
            } else { timeout };
            // A bounded public inventory uses its side ID, even when the
            // connection was idle. A late list must not poison the runner or
            // frame the next operation as its own answer.
            let result = if bounded_list && self.live().concurrent_reads {
                let _read = state.side.begin().ok_or(AhapError::Read(ReadFailure::Unavailable))?;
                let result = state.side.read(method, params.clone(), timeout, Some(self.timeout));
                // Only a proved dead connection follows existing recovery;
                // a slow or missing list answer does not poison it.
                if state.eof.load(Ordering::Acquire) { state.close_before_send(); }
                result
            } else {
                rpc(state, method, params.clone(), timeout, &self.harness)
            };
            if let Err(error) = &result {
                if retry_after(error, state.transport_closed, state.write_restart_safe, attempted, self.owner_managed, method) { continue; }
                if matches!(error, AhapError::BeforeSend) && state.transport_closed && state.write_restart_safe && is_write(method) {
                    return Err(closed_write_reason(self.owner_managed));
                }
            }
            return result;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn write_restart_requires_local_non_submission_and_no_previous_attempt() {
        for (error, closed, safe, attempted, owned, method, expected) in [
            (AhapError::BeforeSend, true, true, false, false, "sendMessage", true),
            (AhapError::OutcomeUnknown, true, true, false, false, "sendMessage", false),
            (AhapError::Remote, true, true, false, false, "sendMessage", false),
            (AhapError::BeforeSend, false, true, false, false, "sendMessage", false),
            (AhapError::BeforeSend, true, false, false, false, "sendMessage", false),
            (AhapError::BeforeSend, true, true, true, false, "sendMessage", false),
            (AhapError::BeforeSend, true, true, false, true, "sendMessage", false),
            (AhapError::BeforeSend, true, true, false, false, "init", false),
        ] { assert_eq!(retry_after(&error, closed, safe, attempted, owned, method), expected); }
    }
    #[test]
    fn restart_failure_is_static_and_distinguishes_actual_stage() {
        let cases = [
            (AhapError::BeforeSend, "runner could not start or write handshake"),
            (AhapError::Protocol, "runner capabilities or protocol changed"),
            (AhapError::Initialization { phase: "init", cause: Box::new(AhapError::NotSubmitted("do not expose remote detail".into())) },
                "init handshake failed: runner rejected handshake"),
            (AhapError::Initialization { phase: "initialize", cause: Box::new(AhapError::OutcomeUnknown) },
                "initialize handshake failed: connection lost or handshake outcome unknown"),
        ];
        for (error, expected) in cases { assert_eq!(startup_reason(&error), expected); }
        assert!(matches!(closed_write_reason(true), AhapError::NotSubmitted(reason) if reason.contains("reacquire writer lease")));
        assert!(matches!(closed_write_reason(false), AhapError::NotSubmitted(reason) if reason.contains("replacement runner closed")));
    }
    #[test]
    fn prior_unknown_mutation_and_timeout_cannot_reopen_for_another_write() {
        for (closed, reaped, safe, owned, attempted, method, expected) in [
            (true, false, true, false, false, "createSession", true),
            (true, false, false, false, false, "createSession", false),
            // A read ran out of time: nothing was submitted, so a waiting write may use a new runner.
            (false, true, true, false, false, "createSession", true),
            (false, true, true, false, false, "sendMessage", true),
            (false, true, true, true, false, "sendMessage", false),
            (false, true, true, false, true, "sendMessage", false),
            // A write ran out of time: its outcome is unknown.
            (false, true, false, false, false, "sendMessage", false),
            (true, false, true, true, false, "createSession", false),
            (true, false, false, true, false, "listSessions", false),
            (true, false, true, false, true, "createSession", false),
            (true, false, false, false, false, "listSessions", true),
            (false, true, false, false, false, "listSessions", true),
        ] { assert_eq!(may_replace(closed, reaped, safe, owned, attempted, method), expected); }
    }
}
