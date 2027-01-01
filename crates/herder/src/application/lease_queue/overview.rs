//! The short list an agent reads before it takes a shared resource (no I/O).

use super::notice::{purpose, until};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

fn name(entry: &Value) -> Value {
    entry["session_id"].clone()
}

/// Who has it, until when, why and who waits; nothing for a free resource.
fn occupancy(lease: &Value) -> Map<String, Value> {
    let mut row = Map::new();
    if lease["unavailable"] == true {
        row.insert("unavailable".into(), json!(true));
    }
    let holder = &lease["holder"];
    if holder.is_object() {
        row.insert("holder".into(), name(holder));
        row.insert("expires".into(), json!(until(holder)));
        if let Some(purpose) = purpose(holder) {
            row.insert("purpose".into(), json!(purpose));
        }
        if holder["until"].is_string() {
            row.insert("until".into(), holder["until"].clone());
        }
    }
    if let Some(queue) = lease["queue"].as_array().filter(|queue| !queue.is_empty()) {
        row.insert("queue".into(), queue.iter().map(name).collect());
    }
    row
}

/// `known`: registered resources with what they are. `live`: whatever is held
/// or waited for now, registered or not.
pub fn overview(known: Vec<(String, String)>, live: Vec<(String, Value)>) -> Vec<Value> {
    let mut rows: BTreeMap<String, Map<String, Value>> =
        known.into_iter().map(|(resource, what)| (resource, Map::from_iter([("what".into(), json!(what))]))).collect();
    for (resource, lease) in live {
        rows.entry(resource).or_default().extend(occupancy(&lease));
    }
    rows.into_iter()
        .map(|(resource, mut row)| {
            row.insert("resource_ref".into(), json!(resource));
            Value::Object(row)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_free_resource_is_a_name_and_a_taken_one_tells_who_and_why() {
        // 2026-12-24T13:10:00Z
        let held = json!({
            "holder": {"session_id":"a","expires_at":1_798_117_800,"holder_info":{"purpose":"rollout"},"until":"run:7"},
            "queue": [{"session_id":"b"}]
        });
        let bare = json!({"holder": {"session_id":"c","expires_at":1_798_117_800,"holder_info":null,"until":null}, "queue": []});
        assert_eq!(
            json!(overview(
                vec![("phone".into(), "Samsung".into()), ("herder-restart".into(), "service".into())],
                vec![("herder-restart".into(), held), ("unregistered".into(), bare), ("broken".into(), json!({"unavailable":true}))],
            )),
            json!([
                {"resource_ref":"broken","unavailable":true},
                {"resource_ref":"herder-restart","what":"service","holder":"a","expires":"16:10 MSK 24.12","purpose":"rollout","until":"run:7","queue":["b"]},
                {"resource_ref":"phone","what":"Samsung"},
                {"resource_ref":"unregistered","holder":"c","expires":"16:10 MSK 24.12"},
            ])
        );
    }
}
