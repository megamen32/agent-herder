//! Synchronous ZCode `sendMessage` (`queue: false`), port of `src/adapters/zcode.ts`
//! 2566-2648. Decisions are pure: the gate, the acknowledgement, the resume check and
//! the pending-permission text. `send` only sequences the native calls through the
//! `SyncTransport` seam, so the orchestration is tested without a socket.
use super::connection::{ZcodeConnection, ZcodeConnectionError};
use super::send_plan::{self, Admitted, AckFault, Request, Route, SyncFailure};
use crate::adapters::zcode::admission;
use serde_json::{Value, json};
use std::time::Duration;
use turn::TurnStart;

pub mod budget;
pub mod native;
pub mod turn;
#[cfg(test)]
mod tests;

const SERVICE: &str = "zcode-agent";
const IO: Duration = Duration::from_secs(5);
/// One budget for the whole synchronous operation (baseline read, prompt, turn wait), counted from
/// the start of the baseline read. It stays inside the owner's RPC deadline (20 s): an operation
/// that outlived it would kill the runner before the admission is journaled, and the input would
/// stay pending. TS allows 30 s; the RPC bounds it here.
pub const TURN_START_BUDGET: Duration = Duration::from_secs(15);
const TURN_POLL: Duration = Duration::from_millis(250);

pub const PENDING_PERMISSION: &str = "ZCode ожидает вашего разрешения. Ответьте на запрос в этой сессии, затем продолжите работу.";
pub const HELD_REFUSAL: &str = "Чат явно остановлен; автоматическая отправка запрещена.";
pub const BUDGET_SPENT: &str = "ZCode sendMessage budget is spent before the prompt: the command was not sent.";
pub const NOT_ACKNOWLEDGED: &str = "ZCode sendPrompt did not acknowledge prompt admission";
pub const OTHER_SESSION: &str = "ZCode sendPrompt acknowledged a different session";
pub const OUTCOME_UNKNOWN: &str = "UNKNOWN: ZCode sendPrompt outcome is unknown; do not retry";
pub const RESUME_REJECTED: &str = "ZCode resumeSession did not confirm the session";
pub const TURN_FAILED: &str =
    "ZCode turn failed after the input was admitted; do not send it again.";

/// Narrow seam: production binds it to the native connection, tests bind a fake.
#[allow(async_fn_in_trait)]
pub trait SyncTransport {
    async fn call(
        &mut self,
        service: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, ZcodeConnectionError>;
}

impl SyncTransport for ZcodeConnection {
    async fn call(
        &mut self,
        service: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, ZcodeConnectionError> {
        Ok(self.request(service, method, params, IO).await?.payload)
    }
}

/// What the native call returned, reduced to what the decision needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply<'a> {
    Ack(&'a Value),
    /// A remote error whose text decides the resume.
    Remote(&'a str),
    /// Timeout or lost socket after send: the write may have happened.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Admitted(Admitted),
    Resume,
    Fail(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Admitted(Admitted),
    /// Admitted, and the native turn failed afterwards: reported, never sent again.
    TurnFailed(String),
    /// Admitted, and the turn did not start before the deadline: still admitted.
    Pending(Admitted),
    Refused(String),
    Failed(String),
}

/// Observed state that gates the send, read by the edge before any write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gate<'a> {
    pub held: bool,
    pub permission: Option<&'a str>,
}

/// Same as TS `pendingPermissionError`: a non-empty `runtime.pendingRequestIds`.
pub fn pending_permission(snapshot: &Value) -> Option<&'static str> {
    snapshot
        .pointer("/runtime/pendingRequestIds")
        .and_then(Value::as_array)
        .is_some_and(|ids| !ids.is_empty())
        .then_some(PENDING_PERMISSION)
}

/// Refusal text for the gate, or `None` when the send may proceed. Reuses the
/// route order so the sync path cannot drift from the conversation path.
pub fn admit_gate(gate: &Gate<'_>) -> Option<String> {
    let request = Request {
        queue: false,
        steer: false,
        durable_queue: false,
        has_images: false,
        recovery_boundary: false,
        held: gate.held,
        pending_permission: gate.permission,
    };
    match send_plan::route(request) {
        Err(refusal) => Some(refusal.reason().to_owned()),
        // With every conversation flag off, the only route left is Sync.
        Ok(Route::Sync | Route::Queue | Route::Steer) => None,
    }
}

/// Maps one `sendPrompt` result to the next step. Resume only on an inactive-session
/// error and only once; a timeout or lost socket is never replayed.
pub fn step(reply: Reply<'_>, session: &str, may_resume: bool) -> Step {
    match reply {
        Reply::Ack(ack) => match send_plan::sync_ack(ack, session) {
            Ok(admitted) => Step::Admitted(admitted),
            Err(AckFault::NotAccepted) => Step::Fail(NOT_ACKNOWLEDGED.into()),
            Err(AckFault::OtherSession) => Step::Fail(OTHER_SESSION.into()),
        },
        Reply::Remote(message)
            if may_resume && send_plan::after_sync_failure(message) == SyncFailure::Resume =>
        {
            Step::Resume
        }
        Reply::Remote(message) => Step::Fail(message.into()),
        Reply::Unknown => Step::Fail(OUTCOME_UNKNOWN.into()),
    }
}

/// `resumeSession` confirms the session when the nested `session` object wins over
/// the root, as in TS `sessionInfoFromPayload`.
pub fn resume_matches(payload: &Value, session: &str) -> bool {
    let nested = &payload["session"];
    let source = if nested.as_object().is_some_and(|m| !m.is_empty()) {
        nested
    } else {
        payload
    };
    source["sessionId"].as_str() == Some(session)
}

fn reply(result: &Result<Value, ZcodeConnectionError>) -> Reply<'_> {
    match result {
        Ok(ack) => Reply::Ack(ack),
        Err(ZcodeConnectionError::RemoteRpcError(message)) => Reply::Remote(message.as_str()),
        Err(_) => Reply::Unknown,
    }
}

/// Edge: check the gate, send once, resume once on an inactive session. After the
/// resume the gate is observed again (stop hold and the snapshot's pending permissions)
/// and admitted before the second send, so a resume cannot bypass a new hold.
pub async fn send<T: SyncTransport>(
    transport: &mut T,
    gate: &Gate<'_>,
    held_now: &dyn Fn(&str) -> bool,
    workspace: &Value,
    session: &str,
    input_id: &str,
    content: &str,
) -> Outcome {
    if let Some(refusal) = admit_gate(gate) {
        return Outcome::Refused(refusal);
    }
    let params = send_plan::sync_params(workspace, session, input_id, content);
    let first = step(reply(&prompt(transport, &params).await), session, true);
    let last = match first {
        Step::Resume => match resumed(transport, workspace, session).await {
            Some(snapshot) => {
                let fresh = Gate {
                    held: held_now(session),
                    permission: pending_permission(&snapshot),
                };
                if let Some(refusal) = admit_gate(&fresh) {
                    return Outcome::Refused(refusal);
                }
                step(reply(&prompt(transport, &params).await), session, false)
            }
            None => Step::Fail(RESUME_REJECTED.into()),
        },
        other => other,
    };
    match last {
        Step::Admitted(admitted) => Outcome::Admitted(admitted),
        Step::Fail(message) => Outcome::Failed(message),
        Step::Resume => Outcome::Failed(RESUME_REJECTED.into()),
    }
}

/// The synchronous send as TS `sendMessage` runs it: the gated prompt, then the wait for the
/// admitted input's native turn. The gate and the prompt are `send`; this adds the baseline read
/// before the prompt and the turn wait after it, so `send` keeps its exact call sequence.
#[allow(clippy::too_many_arguments)]
pub async fn send_and_await<T: SyncTransport>(
    transport: &mut T,
    gate: &Gate<'_>,
    held_now: &dyn Fn(&str) -> bool,
    workspace: &Value,
    session: &str,
    input_id: &str,
    content: &str,
    budget: Duration,
) -> Outcome {
    if let Some(refusal) = admit_gate(gate) {
        return Outcome::Refused(refusal);
    }
    let started = tokio::time::Instant::now();
    let mut bounded = Bounded { inner: transport, deadline: started + budget };
    let baseline = event_baseline(&mut bounded, workspace, session).await;
    // A baseline that spent the budget leaves no time for a prompt: nothing was sent, so the
    // refusal is proven.
    if budget::remaining(budget, started.elapsed()).is_none() {
        return Outcome::Refused(BUDGET_SPENT.into());
    }
    match send(&mut bounded, gate, held_now, workspace, session, input_id, content).await {
        Outcome::Admitted(admitted) => {
            match await_turn(&mut bounded, workspace, session, input_id, baseline, started, budget).await {
                TurnStart::Started(turn) => Outcome::Admitted(Admitted {
                    turn_id: turn.or(admitted.turn_id.clone()),
                    ..admitted
                }),
                TurnStart::Failed => Outcome::TurnFailed(TURN_FAILED.into()),
                TurnStart::Pending => Outcome::Pending(admitted),
            }
        }
        other => other,
    }
}

/// Bounds every native call of one synchronous send by the deadline of its budget. A call cut by
/// the deadline is a timeout: a cut prompt is an unknown outcome, a cut read is no reading.
struct Bounded<'a, T> {
    inner: &'a mut T,
    deadline: tokio::time::Instant,
}

impl<T: SyncTransport> SyncTransport for Bounded<'_, T> {
    async fn call(
        &mut self,
        service: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, ZcodeConnectionError> {
        tokio::time::timeout_at(self.deadline, self.inner.call(service, method, params))
            .await
            .unwrap_or(Err(ZcodeConnectionError::TimedOut))
    }
}

/// The runtime's event sequence before the prompt (TS `baseline.runtime.eventSeq`). An unreadable
/// session leaves no baseline, and the events are then read from the start of the window.
async fn event_baseline<T: SyncTransport>(transport: &mut T, workspace: &Value, session: &str) -> Option<u64> {
    let mut args = workspace.as_object().cloned().unwrap_or_default();
    args.insert("sessionId".into(), json!(session));
    args.insert("runtimePolicy".into(), json!("existing-only"));
    args.insert("messageLimit".into(), json!(1));
    let payload = transport
        .call(SERVICE, "readSession", json!([Value::Object(args)]))
        .await
        .ok()?;
    payload.pointer("/runtime/eventSeq").and_then(Value::as_u64)
}

/// Polls the events after the baseline until this input's turn starts, fails, or the budget is
/// spent. A read error is not a decision: the poll goes on while time is left. No read starts
/// once the budget is spent, so an admitted input whose budget ran out returns at once.
async fn await_turn<T: SyncTransport>(
    transport: &mut T,
    workspace: &Value,
    session: &str,
    input_id: &str,
    baseline: Option<u64>,
    started: tokio::time::Instant,
    budget: Duration,
) -> TurnStart {
    loop {
        if budget::remaining(budget, started.elapsed()).is_none() {
            return TurnStart::Pending;
        }
        let mut args = workspace.as_object().cloned().unwrap_or_default();
        args.insert("sessionId".into(), json!(session));
        args.insert("limit".into(), json!(200));
        if let Some(seq) = baseline {
            args.insert("afterSeq".into(), json!(seq));
        }
        if let Ok(payload) = transport
            .call(SERVICE, "readSessionEvents", json!([Value::Object(args)]))
            .await
        {
            let decided = turn::decide(&admission::events(&payload), input_id);
            if decided != TurnStart::Pending {
                return decided;
            }
        }
        let Some(left) = budget::remaining(budget, started.elapsed()) else {
            return TurnStart::Pending;
        };
        tokio::time::sleep(budget::pause(TURN_POLL, left)).await;
    }
}

async fn prompt<T: SyncTransport>(
    transport: &mut T,
    params: &Value,
) -> Result<Value, ZcodeConnectionError> {
    transport.call(SERVICE, "sendPrompt", json!([params])).await
}

/// The resume snapshot when `resumeSession` confirms this session.
async fn resumed<T: SyncTransport>(transport: &mut T, workspace: &Value, session: &str) -> Option<Value> {
    let mut args = workspace.as_object().cloned().unwrap_or_default();
    args.insert("sessionId".into(), json!(session));
    transport
        .call(SERVICE, "resumeSession", json!([Value::Object(args)]))
        .await
        .ok()
        .filter(|payload| resume_matches(payload, session))
}
