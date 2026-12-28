pub mod delivery;
pub mod holds;
use herder::application::scoped_stop::migration_quarantine::digest;
use serde::Deserialize;
use serde_json::{json, Value};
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
        _ => return Err("unsupported_source"),
    };
    Ok(
        json!({"source_sha256":digest(&bytes),"counts":counts,"partial":true,"writer_handoff":false}),
    )
}
