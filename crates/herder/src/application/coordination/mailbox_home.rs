//! Where a herder's mail lives when `AGENT_HERDER_MAIL_HOME` names another
//! machine. These are the decisions only: what the variable means, what a
//! failed forward answers, and which arguments travel. The shell in
//! `owner_coordination` sends the calls over meshd and never writes local files
//! for them, because that would split the mail between two homes.

use super::mailbox;
use crate::application::fleet::meshd::wire::{self, MeshdFailure};
use serde_json::{Value, json};

pub const VARIABLE: &str = "AGENT_HERDER_MAIL_HOME";

/// The value that is not a roster key; mail stays on this machine.
pub const INVALID: &str = "invalid_endpoint_id";

pub const INVALID_WARNING: &str = "[agent-herder] warning: AGENT_HERDER_MAIL_HOME is not a meshd roster key (64 lowercase hex digits); mail stays on this machine";

/// `Ok(None)`: unset or blank, mail stays local. `Ok(Some(key))`: every mailbox
/// call goes to the herder at `key`. `Err`: not a roster key, mail stays local.
pub fn home(raw: Option<&str>) -> Result<Option<String>, &'static str> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(key) if wire::is_endpoint_id(key) => Ok(Some(key.to_owned())),
        Some(_) => Err(INVALID),
    }
}

/// The reply of a mailbox call whose mail home did not answer. Reads and
/// anything that never left this machine have no effect; a write that may have
/// arrived is `unknown`, so the caller checks the topic before writing again.
/// A refusal from the mail home is passed on with its own code; the one that
/// says "still running" leaves a write unknown.
pub fn failure(tool: &str, cause: MeshdFailure) -> Value {
    match cause {
        MeshdFailure::Refused(code) => {
            let running = code == "fleet_read_deadline" && !wire::is_read_only(tool);
            json!({"code": code, "effect": if running { "unknown" } else { "none" }})
        }
        other => {
            let known_no_effect = wire::is_read_only(tool) || other.before_dispatch();
            let effect = if known_no_effect { "none" } else { "unknown" };
            let hint = if known_no_effect {
                "nothing was written: the mail home is unreachable, so retry when it is back; the mail is not kept on this machine"
            } else {
                "the letter may have arrived: read the topic before writing again, or repeat with the same nonce"
            };
            json!({"code": "mail_home_unreachable", "effect": effect, "reason": other.code(), "hint": hint})
        }
    }
}

/// The only field of a reply that carries the mail home's own error.
pub const SEALED: &str = "mailHomeError";

/// Meshd passes on answers and bare codes, so the error of a mailbox tool
/// travels inside an answer. `None`: not such an error.
pub fn seal(tool: &str, error: Option<&Value>) -> Option<Value> {
    error.filter(|_| mailbox::TOOLS.contains(&tool)).map(|error| json!({ (SEALED): error }))
}

/// The answer of the mail home, or the error it sealed.
pub fn open(value: Value) -> Result<Value, Value> {
    match value {
        Value::Object(mut map) if map.len() == 1 && map.contains_key(SEALED) => {
            Err(map.remove(SEALED).unwrap_or_default())
        }
        answer => Ok(answer),
    }
}

#[cfg(test)]
#[path = "mailbox_home_tests.rs"]
mod tests;

