//! Pure request mapping for ZCode `sendMessage` on the combined AHAP binary.
//! Reads the options as TS `SendMessageOptions` does and decides the route; the
//! Writer and the sync edge only sequence the native calls.
use super::send_plan::{self, Admitted, Refusal, Request, Route};
use crate::adapters::external_registry::Backend;
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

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
