//! Pure decisions for the ZCode cold Queue send. Port of the gates that
//! `sendHerderQueuedMessage` in `src/adapters/zcode.ts` applies around the lifecycle
//! boundary: request admission, stop and idle checks, the prepared-state proof of
//! `assertZcodePreparedContinuation`, and the outcome of the send. No I/O and no clock:
//! the edge reads rows, calls `subscribeConversationV4`, and passes the results in.
use super::cold_continuation::{self, Failure, Preflight, Probe, canonical};
use serde_json::Value;

#[cfg(test)]
mod tests;

const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

/// The request fields the gate reads from `SendMessageOptions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request<'a> {
    pub queue: bool,
    pub steer: bool,
    pub input_id: Option<&'a str>,
    pub durable_delivery: bool,
    pub recovery_boundary: bool,
}

/// A refusal before the lifecycle boundary. `reason` is the exact text the TS path returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Unavailable,
    Stopped,
    RuntimeNotIdle,
    RuntimeUnverified,
    Preparation(Failure),
}

impl Refusal {
    pub fn reason(self) -> String {
        match self {
            Refusal::Unavailable => {
                "ZCode controlled Queue preparation is unavailable for this request.".into()
            }
            Refusal::Stopped => "ZCode session is explicitly stopped.".into(),
            Refusal::RuntimeNotIdle => {
                "ZCode current native runtime does not permit idle Queue preparation.".into()
            }
            Refusal::RuntimeUnverified => "ZCode native runtime state is unverified.".into(),
            Refusal::Preparation(code) => {
                format!("ZCode Queue preparation refused: {}", code.code())
            }
        }
    }
}

/// Error text for a failure after the lifecycle boundary. Admission is then unknown.
pub fn crossed_boundary(code: Failure) -> String {
    format!(
        "ZCode Queue preparation crossed the lifecycle boundary: {}",
        code.code()
    )
}

/// Request-shape gate. Only a Queue (not steer) send with an opaque, non-blank input id,
/// no durable-delivery or recovery boundary, on a supporting build, may prepare the session.
pub fn admit(supported: bool, request: Request) -> Result<(), Refusal> {
    let input_ok = request.input_id.is_some_and(|id| {
        !id.trim().is_empty() && !id.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
    });
    let allowed = supported
        && request.queue
        && !request.steer
        && input_ok
        && !request.durable_delivery
        && !request.recovery_boundary;
    if allowed {
        Ok(())
    } else {
        Err(Refusal::Unavailable)
    }
}

/// Stop hold checked before the first read. A held session is never prepared.
pub fn pre_stop(held: bool) -> Result<(), Refusal> {
    if held { Err(Refusal::Stopped) } else { Ok(()) }
}

/// Stop hold checked again after the boundary, which throws as a typed failure.
pub fn boundary_stop(held: bool) -> Result<(), Failure> {
    if held {
        Err(Failure::NativeHumanStop)
    } else {
        Ok(())
    }
}

/// JS-style truthiness of an optional runtime marker: null, false, zero, "" and missing are false.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

fn no_pending(runtime: &Value) -> bool {
    runtime["pendingRequestIds"]
        .as_array()
        .is_some_and(Vec::is_empty)
}

/// Idle proof of one `readSession` payload: the exact session, status `idle`, no active
/// turn or kind, and an array of pending requests that is empty.
fn idle_payload(session_id: &str, payload: &Value) -> bool {
    let runtime = &payload["runtime"];
    cold_continuation::probe_from_payload(session_id, payload) == Probe::Loaded
        && payload["session"]["status"] == "idle"
        && !truthy(runtime.get("activeTurnId"))
        && !truthy(runtime.get("activeTurnKind"))
        && no_pending(runtime)
}

/// First existing-only read before preparation. Only the exact runtime-not-ready error
/// continues; any other error leaves the native runtime unverified.
pub fn idle_read(session_id: &str, read: &Result<Value, String>) -> Result<(), Refusal> {
    match read {
        Ok(payload) if idle_payload(session_id, payload) => Ok(()),
        Ok(_) => Err(Refusal::RuntimeNotIdle),
        Err(message) => match cold_continuation::probe_from_remote_error(message) {
            Probe::RuntimeNotReady => Ok(()),
            _ => Err(Refusal::RuntimeUnverified),
        },
    }
}

/// Queue snapshot proof: exact session, safe revision, an empty queue with a boolean
/// auto-drain flag, and a settled control state for a draft or errored live session or an
/// ended successful one.
fn queue_settled(session_id: &str, snapshot: &Value) -> bool {
    let queue = &snapshot["queue"];
    let control = &snapshot["control"];
    let revision_ok = snapshot["revision"]
        .as_f64()
        .is_some_and(|r| r.fract() == 0.0 && r.abs() <= MAX_SAFE);
    let phase_ok = match control["phase"].as_str() {
        Some("draft" | "error") => control["sessionEnded"] == false,
        Some("completedSuccess") => control["sessionEnded"] == true,
        _ => false,
    };
    snapshot["sessionId"] == session_id
        && revision_ok
        && queue["items"].as_array().is_some_and(Vec::is_empty)
        && queue["autoDrain"].is_boolean()
        && control["activeWorks"].as_array().is_some_and(Vec::is_empty)
        && control.get("apiRetry") == Some(&Value::Null)
        && control["stopState"] == "idle"
        && control["canStop"] == false
        && phase_ok
}

/// Post-boundary proof, the Rust twin of `assertZcodePreparedContinuation`. Checks run in
/// the TS order: runtime idle, queue settled, model equal to the preflight selection, and
/// every persisted permission field equal (a growing rules revision is allowed).
pub fn prepared(before: &Preflight, runtime: &Value, queue: &Value) -> Result<(), Failure> {
    let session_ok = runtime["session"]["sessionId"] == before.session_id.as_str()
        && runtime["session"]["status"] == "idle"
        && !truthy(runtime["runtime"].get("activeTurnId"))
        && !truthy(runtime["runtime"].get("activeTurnKind"))
        && no_pending(&runtime["runtime"]);
    if !session_ok {
        return Err(Failure::RuntimeNotIdle);
    }
    if !queue_settled(&before.session_id, queue) {
        return Err(Failure::QueueNotEmpty);
    }
    let settings = &runtime["settings"];
    let model_ok = canonical(&settings["model"]["current"])
        == canonical(&Value::Object(before.model_selection.clone()));
    if !model_ok {
        return Err(Failure::ModelChanged);
    }
    let permission_ok = before.permission.iter().all(|(key, value)| {
        settings["permission"]
            .get(key)
            .is_some_and(|current| canonical(current) == canonical(value))
    });
    if permission_ok {
        Ok(())
    } else {
        Err(Failure::PermissionChanged)
    }
}

/// What the edge does with the send result. Only a clean acceptance is kept; anything
/// else is admission-unknown and must never be retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    Keep,
    AdmissionUnknown,
}

pub fn after_send(ok: bool, not_submitted: bool) -> Sent {
    if ok && !not_submitted {
        Sent::Keep
    } else {
        Sent::AdmissionUnknown
    }
}
