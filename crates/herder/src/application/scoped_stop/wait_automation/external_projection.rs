//! Narrow read-only forwarding of already-authorized canonical external waits.
use serde_json::{Value,json};
use std::collections::BTreeMap;

pub const EXTERNAL_WAIT_LIMIT: usize = 200;
const MAX_BYTES: usize = 64 * 1024;
const MAX_DATE_MS: u64 = 8_640_000_000_000_000;

#[derive(Default)]
pub struct ExternalWaitProjection {
    rows: BTreeMap<(String,String,String), Value>,
    bytes: usize,
}

impl ExternalWaitProjection {
    // False means malformed, conflicting or truncated; do not claim complete.
    // No target payload, provider fields or labels cross this projection.
    pub fn insert(&mut self, row: &Value) -> bool {
        let Some(waiter) = row["waiter"].as_str().filter(|v| super::wait_sources::valid_id(v)) else {return false};
        let Some(target) = row["target_ref"].as_str().filter(|v| super::wait_sources::valid_id(v)) else {return false};
        let Some(kind) = row["kind"].as_str() else {return false};
        let mut projected = json!({"waiter":waiter,"kind":kind,"target_ref":target});
        match kind {
            "timer" => {
                let Some(due) = row["due_unix_ms"].as_u64().filter(|v| *v <= MAX_DATE_MS) else {return false};
                projected["due_unix_ms"] = json!(due);
            }
            "workflow_run" if row.get("due_unix_ms").is_none() => {}
            "process" if row.get("due_unix_ms").is_none() => {
                let Some(status) = row["status"].as_str().filter(|v| matches!(*v,"pending"|"running"|"ended"|"unknown")) else {return false};
                projected["status"] = json!(status);
                match (row.get("deadline_unix_ms"),row.get("expired")) {
                    (None,None) => {}
                    (Some(deadline),Some(expired)) => {
                        let Some(deadline) = deadline.as_u64().filter(|v| *v <= MAX_DATE_MS) else {return false};
                        let Some(expired) = expired.as_bool() else {return false};
                        projected["deadline_unix_ms"] = json!(deadline);
                        projected["expired"] = json!(expired);
                    }
                    _ => return false,
                }
            }
            _ => return false,
        }
        let key = (waiter.to_owned(),kind.to_owned(),target.to_owned());
        if let Some(previous) = self.rows.get(&key) {return previous == &projected}
        let size = 2*(waiter.len()+target.len()) + 128;
        if self.rows.len() >= EXTERNAL_WAIT_LIMIT || self.bytes+size > MAX_BYTES {return false}
        self.bytes += size;
        self.rows.insert(key,projected);
        true
    }

    pub fn into_rows(self) -> Vec<Value> {
        self.rows.into_values().collect()
    }
}
