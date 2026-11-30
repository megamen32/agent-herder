pub mod delivery;
pub mod holds;
use herder::application::scoped_stop::migration_quarantine::digest;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, fs, path::Path};

#[derive(Deserialize)]
struct Stops {
    version: u32,
    sessions: Vec<Stop>,
}

#[derive(Deserialize)]
struct Stop {
    id: String,
    harness: String,
    active: bool,
    stop: Evidence,
}

#[derive(Deserialize)]
struct Evidence {
    id: String,
    at: String,
}

#[derive(Deserialize)]
struct Inbox {
    version: u32,
    messages: Vec<Message>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    id: String,
    session_id: String,
    active_turn: Option<ActiveTurn>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveTurn {
    harness: String,
    identity: String,
    input_id: String,
    state: String,
}

/// A legacy file identifies neither a verified principal nor an enrolled instance.
/// Report aggregate observations only. Inventory grants no writer authority.
pub fn inventory(source: &Path) -> Result<Value, &'static str> {
    let bytes = fs::read(source).map_err(|_| "source_unavailable")?;
    let counts = match source.file_name().and_then(|name| name.to_str()) {
        Some("human-stops.json") => {
            let stops: Stops = serde_json::from_slice(&bytes).map_err(|_| "invalid_stop_file")?;
            if stops.version != 1 {
                return Err("unsupported_version");
            }
            let mut targets = HashSet::new();
            for row in &stops.sessions {
                if row.id.is_empty()
                    || row.harness.is_empty()
                    || row.stop.id.is_empty()
                    || row.stop.at.is_empty()
                    || !targets.insert((&row.harness, &row.id))
                {
                    return Err("unresolved_stop");
                }
            }
            let active = stops.sessions.iter().filter(|row| row.active).count();
            json!({"active":active,"cleared":stops.sessions.len()-active})
        }
        Some("deferred-messages.json") => {
            let inbox: Inbox = serde_json::from_slice(&bytes).map_err(|_| "invalid_inbox")?;
            if inbox.version != 1 {
                return Err("unsupported_version");
            }
            let mut ids = HashSet::new();
            let mut keys = HashSet::new();
            let mut regular = 0;
            let mut pending = 0;
            for message in &inbox.messages {
                if message.session_id.is_empty()
                    || message.id.is_empty()
                    || !ids.insert(&message.id)
                {
                    return Err("unresolved_message");
                }
                if let Some(turn) = &message.active_turn {
                    if turn.harness.is_empty()
                        || turn.identity.is_empty()
                        || turn.input_id.is_empty()
                        || !keys.insert((&turn.harness, &message.session_id, &turn.input_id))
                    {
                        return Err("unresolved_active_input");
                    }
                    pending += usize::from(turn.state == "pending");
                } else {
                    regular += 1;
                }
            }
            json!({"messages":inbox.messages.len(),"regular":regular,"exact_turn_pending":pending})
        }
        _ => return Err("unsupported_source"),
    };
    Ok(
        json!({"source_sha256":digest(&bytes),"counts":counts,"partial":true,"writer_handoff":false}),
    )
}
