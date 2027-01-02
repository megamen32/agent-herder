use super::{json, JournalValue, Value};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Row {
    #[serde(rename = "ref")]
    session_ref: String,
    title: String,
    left: String,
    next: String,
}

#[derive(Deserialize)]
struct Scan {
    kept: Vec<Row>,
    seen: BTreeSet<String>,
    stalled: BTreeSet<String>,
    fresh: Vec<Row>,
}

// Absence from the successfully read statuses is not evidence of completion.
fn reconcile(scan: Scan) -> Vec<Row> {
    let replacements: BTreeSet<_> = scan
        .fresh
        .iter()
        .map(|row| row.session_ref.as_str())
        .collect();
    let mut kept = scan.kept;
    kept.retain(|row| {
        !replacements.contains(row.session_ref.as_str())
            && (!scan.seen.contains(&row.session_ref) || scan.stalled.contains(&row.session_ref))
    });
    kept.extend(scan.fresh);
    kept
}

pub(super) fn decision(call: &Value) -> JournalValue {
    let result = match call["name"].as_str() {
        Some("unfinished-review.reconcile") => serde_json::from_value::<Scan>(call["args"].clone())
            .map(|scan| json!(reconcile(scan)))
            .map_err(|error| format!("invalid unfinished-review scan: {error}")),
        // Old saved recipes can still resume with an unknown pending decision.
        _ => Err("unknown decision".into()),
    };
    match result {
        Ok(value) => JournalValue::Ok {
            ok: true,
            value,
            rev: 0,
            issued_rev: 0,
        },
        Err(error) => JournalValue::Err {
            ok: false,
            error,
            rev: 0,
            issued_rev: 0,
        },
    }
}

#[cfg(test)]
mod tests;
