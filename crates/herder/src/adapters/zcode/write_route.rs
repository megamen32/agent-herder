//! Pure request mapping for ZCode `sendMessage` on the combined AHAP binary.
//! Reads the options as TS `SendMessageOptions` does and decides the route; the
//! Writer and the sync edge only sequence the native calls.
use super::cold_send;
use super::connection::queue::delivery::WRITER_OPTIONS;
use super::send_plan::{self, Admitted, Refusal, Request, Route};
use super::send_sync::{OTHER_SESSION, OUTCOME_UNKNOWN, Outcome};
use crate::adapters::external_registry::Backend;
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

/// The write the edge performs, decided before any native call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Queue or steer: the Writer takes the normalized options as they are.
    Writer,
    /// Synchronous `sendPrompt` with these exact native arguments.
    Sync {
        input: String,
        content: String,
        command: String,
    },
}

/// A refusal before any write. `Route` carries the user-facing text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    Route(String),
    Invalid,
}

/// What the journal records after a sync send: a receipt when the native side gave a
/// definitive answer, or pending when the outcome is ambiguous (reconcile, never repeat).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settle {
    Record(String),
    Pending,
}

/// Removes the keys that say nothing the route does not already say; the strict Writer rejects
/// them. An empty `images` list is no `images`; a non-empty one is left for `plan`. The owner
/// always sends `activeTurnOnly`: `false` asks for nothing, and `true` is what a steer already is.
pub fn normalize_options(options: &Value) -> Value {
    let mut normalized = options.clone();
    if let Some(map) = normalized.as_object_mut()
        && map.get("images").is_some_and(|v| v.as_array().is_some_and(Vec::is_empty))
    {
        map.remove("images");
    }
    let steer = options["steer"] == true;
    if let Some(map) = normalized.as_object_mut()
        && map.get("activeTurnOnly").is_some_and(|v| v == false || (v == true && steer))
    {
        map.remove("activeTurnOnly");
    }
    normalized
}

fn present(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

/// Route first, then attachments, then the sync arguments, as the TS path orders them.
/// `options` must already be normalized.
pub fn plan(options: &Value, held: bool, permission: Option<&str>) -> Result<Plan, Reject> {
    let route = route(options, held, permission).map_err(|r| Reject::Route(r.reason().to_owned()))?;
    match route {
        Route::Queue | Route::Steer => match unsupported_option(options) {
            Some(key) => Err(Reject::Route(format!(
                "ZCode не поддерживает параметр отправки {key}: команда не отправлена."
            ))),
            None => Ok(Plan::Writer),
        },
        Route::Sync => {
            let input = present(&options["inputId"]).ok_or(Reject::Invalid)?;
            let content = present(&options["message"]).ok_or(Reject::Invalid)?;
            Ok(Plan::Sync {
                input: input.to_owned(),
                content: content.to_owned(),
                command: command_input(&options["origin"], input),
            })
        }
    }
}

/// The first option the queued write does not understand, so the refusal can name it.
fn unsupported_option(options: &Value) -> Option<&str> {
    options
        .as_object()?
        .keys()
        .map(String::as_str)
        .find(|key| !WRITER_OPTIONS.contains(key))
}

/// Journal decision for one sync outcome. Definitive answers (admitted, refused,
/// rejected by the native side) are recorded so the journal does not stay pending.
/// A timeout, a lost socket or an acknowledgement for another session is pending.
pub fn settle(outcome: &Outcome) -> Settle {
    match outcome {
        Outcome::Admitted(_) | Outcome::Pending(_) | Outcome::TurnFailed(_) => Settle::Record("sync-admitted".into()),
        Outcome::Refused(_) => Settle::Record("sync-refused".into()),
        Outcome::Failed(message) if message == OUTCOME_UNKNOWN || message == OTHER_SESSION => Settle::Pending,
        Outcome::Failed(_) => Settle::Record("sync-rejected".into()),
    }
}

/// The `sendMessage` shape the TS runner accepted (`isDeliveryInput`): a boolean `queue`, an
/// optional boolean `steer` never combined with `queue`, no `start`, a message and an input id.
/// A shape that fails here is invalid params, before any native call.
pub fn delivery_shape(options: &Value) -> bool {
    let input = options["inputId"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.encode_utf16().count() <= 4096);
    options["queue"].is_boolean()
        && options.get("steer").is_none_or(Value::is_boolean)
        && !(options["queue"] == true && options["steer"] == true)
        && options.get("start").is_none_or(|v| v != true)
        && options["message"].as_str().is_some_and(|m| !m.is_empty())
        && input
}

/// The cwd a session's write runs in: the directory of its draft, else its native directory,
/// else the process default. A requested cwd must name that same directory.
pub fn session_cwd(
    draft: Option<&str>,
    native: Option<&str>,
    default: &str,
    requested: Option<&str>,
) -> Result<String, String> {
    let base = [draft, native]
        .into_iter()
        .flatten()
        .find(|dir| !dir.is_empty())
        .unwrap_or(default);
    match requested {
        Some(asked) if asked != base => Err(format!(
            "cwd {asked} не совпадает с каталогом сессии {base}: команда не отправлена."
        )),
        _ => Ok(base.to_owned()),
    }
}

/// Automation command prefix, as TS `AGENT_HERDER_AUTOMATION_INPUT_PREFIX`.
pub const AUTOMATION_PREFIX: &str = "agent-herder:auto:";

/// Native input id for a command. Same rule as TS `zcodeInputId`: only the human
/// origin keeps the caller id; any other origin is an automation command.
pub fn command_input(origin: &Value, input: &str) -> String {
    if origin.as_str() == Some("human") || input.starts_with(AUTOMATION_PREFIX) {
        input.to_owned()
    } else {
        format!("{AUTOMATION_PREFIX}{input}")
    }
}

/// Reads the option flags exactly: a non-boolean `queue` or `steer` is not set.
pub fn request<'a>(options: &Value, held: bool, permission: Option<&'a str>) -> Request<'a> {
    Request {
        queue: options["queue"] == true,
        steer: options["steer"] == true,
        durable_queue: options["durableUserDelivery"]["mode"] == "queue",
        has_images: options["images"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        recovery_boundary: options
            .get("recoveryBoundary")
            .is_some_and(|v| !v.is_null()),
        held,
        pending_permission: permission,
    }
}

pub fn route<'a>(
    options: &Value,
    held: bool,
    permission: Option<&'a str>,
) -> Result<Route, Refusal<'a>> {
    send_plan::route(request(options, held, permission))
}

/// The Writer owns one journal generation: it writes only while the journal is
/// Rust-owned and still at the generation this process was started for.
pub fn writable(owner: Backend, journal_generation: u64, generation: u64) -> bool {
    owner == Backend::Rust && journal_generation == generation
}

/// Acknowledgement for a sync admission, with only the fields the native ack confirmed.
pub fn admitted(input: &str, admitted: &Admitted) -> Value {
    let mut reply = json!({"ok": true, "admitted": true, "inputId": input, "pending": false, "nonRetryable": true});
    if let Some(turn) = &admitted.turn_id {
        reply["turnId"] = json!(turn);
    }
    if let Some(revision) = admitted.state_revision {
        reply["acceptedStateRevision"] = json!(revision);
    }
    reply
}

/// Session workspace as the native calls expect it, same three keys as the Writer.
pub fn workspace(cwd: &str) -> Value {
    json!({"workspacePath": cwd, "workspaceIdentity": cwd, "workspaceKey": cwd})
}

/// What the native runtime says about the session before a queued write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Load {
    /// Loaded in the native runtime: the live path takes the write.
    Loaded,
    /// The runtime is not ready: a cold session, restorable only by the cold handoff.
    NotReady,
    /// The state could not be read: nothing is written.
    Unreadable,
}

/// The loaded-runtime read of one session, taken before a write is planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Live {
    /// Loaded, with the pending-permission text when the session waits on one.
    Ready(Option<String>),
    NotReady,
    Unreadable,
}

impl Live {
    /// The residency input and the pending permission the plan reads.
    pub fn split(self) -> (Load, Option<String>) {
        match self {
            Live::Ready(permission) => (Load::Loaded, permission),
            Live::NotReady => (Load::NotReady, None),
            Live::Unreadable => (Load::Unreadable, None),
        }
    }
}

/// Where the planned write goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Residency {
    /// The loaded path: the Writer for queue and steer, the sync edge otherwise.
    Live,
    /// The cold Queue handoff: restore under the lease, then send.
    ColdHandoff,
    /// Refused before any native write, with its user-facing reason.
    Refused(&'static str),
}

pub const COLD_UNAVAILABLE: &str = "ZCode сессия не загружена в нативном рантайме, а холодная отправка для этого запроса недоступна: команда не отправлена.";
pub const LOAD_UNREADABLE: &str = "ZCode не удалось проверить состояние сессии: команда не отправлена.";
pub const REPEATED_INPUT: &str = "ZCode input id уже отправлен: повторная отправка запрещена.";

/// Pure residency decision. A loaded session takes the live path. A cold session takes the
/// cold handoff for a queued write, and only on a process that wired the handoff.
pub fn residency(load: Load, cold_wired: bool, plan: &Plan) -> Residency {
    match load {
        Load::Loaded => Residency::Live,
        Load::NotReady if cold_wired && *plan == Plan::Writer => Residency::ColdHandoff,
        Load::NotReady => Residency::Refused(COLD_UNAVAILABLE),
        Load::Unreadable => Residency::Refused(LOAD_UNREADABLE),
    }
}

/// The fields the cold handoff gate reads from `SendMessageOptions`. The durable and recovery
/// markers are read with JS truthiness, as the TS gate reads them.
pub fn cold_request(options: &Value) -> cold_send::Request<'_> {
    cold_send::Request {
        queue: options["queue"] == true,
        steer: options["steer"] == true,
        input_id: options["inputId"].as_str(),
        durable_delivery: truthy(&options["durableUserDelivery"]),
        recovery_boundary: truthy(&options["recoveryBoundary"]),
    }
}

fn truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}
