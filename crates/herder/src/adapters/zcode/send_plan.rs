//! Pure decisions for ZCode `sendMessage` (port of `src/adapters/zcode.ts` 2514-2648).
//! No I/O and no clock: the edge reads the stop hold, the pending-permission
//! text, the session workspace and the RPC acknowledgement, then passes them in.
use serde_json::{Map, Value, json};

#[cfg(test)]
mod tests;

pub const DURABLE_QUEUE_REFUSAL: &str = "ZCode не подтверждает отложенную очередь: команда «После ответа» не отправлена, чтобы не запустить её сразу.";
pub const HELD_REFUSAL: &str = "Чат явно остановлен; автоматическая отправка запрещена.";

/// Which native admission the request takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// `sendPrompt` RPC, acknowledged synchronously (`queue: false`).
    Sync,
    /// Native V4 `sendConversationCommandV4` with `requestedDelivery: queue`.
    Queue,
    /// Native V4 with `requestedDelivery: guide` (steer).
    Steer,
}

/// The `SendMessageOptions` fields the gate reads, plus the observed session state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request<'a> {
    pub queue: bool,
    pub steer: bool,
    /// `durableUserDelivery.mode === "queue"`: ZCode cannot confirm a deferred-only admission.
    pub durable_queue: bool,
    /// `options.images` is a non-empty list.
    pub has_images: bool,
    pub recovery_boundary: bool,
    /// The human stop store holds this session.
    pub held: bool,
    /// The pending-permission refusal text, when the session waits on a permission.
    pub pending_permission: Option<&'a str>,
}

/// A refusal before any native write. `reason` is the exact user-facing text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal<'a> {
    DurableQueue,
    PendingPermission(&'a str),
    Held,
}

impl Refusal<'_> {
    pub fn reason(&self) -> &str {
        match self {
            Refusal::DurableQueue => DURABLE_QUEUE_REFUSAL,
            Refusal::PendingPermission(message) => message,
            Refusal::Held => HELD_REFUSAL,
        }
    }
}

/// Order matches the TS path: the durable refusal comes first, then the permission
/// gate, then the stop hold. A recovery boundary always takes the conversation route,
/// so the Writer enforces its fence; the TS sync path ignored that boundary.
pub fn route(request: Request<'_>) -> Result<Route, Refusal<'_>> {
    if request.queue && request.durable_queue {
        return Err(Refusal::DurableQueue);
    }
    if let Some(message) = request.pending_permission {
        return Err(Refusal::PendingPermission(message));
    }
    if request.held {
        return Err(Refusal::Held);
    }
    Ok(if request.steer {
        Route::Steer
    } else if request.queue || request.has_images || request.recovery_boundary {
        Route::Queue
    } else {
        Route::Sync
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Image at this index has no non-blank `path`, which is the native ref.
    Attachment(usize),
    NotAList,
}

/// Maps `options.images` to the native `attachments` payload. `None` when absent or empty.
pub fn attachment_payload(images: &Value) -> Result<Option<Value>, Fault> {
    match images {
        Value::Null => Ok(None),
        Value::Array(items) if items.is_empty() => Ok(None),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, image)| attachment(index, image))
            .collect::<Result<Vec<_>, _>>()
            .map(|list| Some(Value::Array(list))),
        _ => Err(Fault::NotAList),
    }
}

fn attachment(index: usize, image: &Value) -> Result<Value, Fault> {
    let path = present(image.get("path").unwrap_or(&Value::Null)).ok_or(Fault::Attachment(index))?;
    let field = |key: &str| image.get(key).cloned().unwrap_or(Value::Null);
    Ok(json!({
        "ref": path,
        "fileName": field("fileName"),
        "mime": field("mimeType"),
        "bytes": field("bytes"),
    }))
}

fn present(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

/// Parameters of the synchronous `sendPrompt` call. Session and input win over the workspace.
pub fn sync_params(workspace: &Value, session: &str, input_id: &str, content: &str) -> Value {
    let mut params: Map<String, Value> = workspace.as_object().cloned().unwrap_or_default();
    params.insert("sessionId".into(), json!(session));
    params.insert("inputId".into(), json!(input_id));
    params.insert("content".into(), json!(content));
    Value::Object(params)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    pub turn_id: Option<String>,
    pub state_revision: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckFault {
    NotAccepted,
    OtherSession,
}

/// Decides admission from a `sendPrompt` acknowledgement. Only a strict `accepted: true`
/// counts, and an acknowledgement for another session is refused.
pub fn sync_ack(ack: &Value, session: &str) -> Result<Admitted, AckFault> {
    if ack["accepted"].as_bool() != Some(true) {
        return Err(AckFault::NotAccepted);
    }
    if present(&ack["sessionId"]).is_some_and(|acked| acked != session) {
        return Err(AckFault::OtherSession);
    }
    let turn_id = present(&ack["turnId"])
        .or_else(|| present(&ack["turn"]["id"]))
        .map(str::to_owned);
    Ok(Admitted {
        turn_id,
        state_revision: ack["stateRevision"].as_u64(),
    })
}

/// Same as the TS regexes `/\bSession (?:is not active|not found):/i` and `/\bnot active\b/i`.
pub fn is_inactive_session(message: &str) -> bool {
    let lower = message.to_lowercase();
    has_phrase(&lower, "session is not active:", false)
        || has_phrase(&lower, "session not found:", false)
        || has_phrase(&lower, "not active", true)
}

fn has_phrase(haystack: &str, phrase: &str, whole_end: bool) -> bool {
    haystack.match_indices(phrase).any(|(at, _)| {
        let starts = haystack[..at].chars().next_back().is_none_or(|c| !word_char(c));
        let ends = !whole_end
            || haystack[at + phrase.len()..].chars().next().is_none_or(|c| !word_char(c));
        starts && ends
    })
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncFailure {
    /// Resume the session once, then send again (TS `resumeSession`).
    Resume,
    Fail,
}

pub fn after_sync_failure(error: &str) -> SyncFailure {
    if is_inactive_session(error) {
        SyncFailure::Resume
    } else {
        SyncFailure::Fail
    }
}
