//! Narrow graph projection of an authorized resource_status overview.
//! Never read lease files or forward raw resource metadata from this facade.
use rmcp::model::CallToolResult;
use serde_json::{Value,json};
use std::collections::BTreeSet;

const MAX_EDGES: usize = 200;
const MAX_BYTES: usize = 64 * 1024;

fn reference(value: &Value) -> Option<&str> {
    value.as_str().filter(|v| !v.is_empty() && v.len() <= 4096 && !v.chars().any(char::is_control))
}

pub(super) fn project(answer: Option<CallToolResult>) -> (Vec<Value>, bool) {
    let Some(answer) = answer.filter(|a| a.is_error != Some(true)).and_then(|a| a.structured_content) else {
        return (Vec::new(),false);
    };
    let Some(resources) = answer["resources"].as_array() else { return (Vec::new(),false) };
    let mut complete = answer["warnings"].as_array().is_none_or(|rows| rows.is_empty());
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    let (mut edges, mut bytes) = (0,0);
    for resource in resources {
        let unavailable = resource["unavailable"] == true;
        complete &= !unavailable;
        let Some(queue) = resource["queue"].as_array() else {
            if resource.get("queue").is_some() || resource["status"] == "waiting" { complete = false; }
            continue;
        };
        if queue.is_empty() { continue; }
        let Some(name) = reference(&resource["resource_ref"]) else { complete = false; continue };
        if !seen.insert(name) { complete = false; continue; }
        let holder = reference(&resource["holder"]);
        if holder.is_none() && !resource["holder"].is_null() { complete = false; }
        let overhead = 2 * (name.len() + holder.map_or(0,str::len)) + 128;
        if bytes + overhead >= MAX_BYTES { complete = false; break; }
        let mut waiting = Vec::new();
        let mut unique = BTreeSet::new();
        for entry in queue {
            let Some(waiter) = reference(entry) else { complete = false; continue };
            if Some(waiter) == holder || !unique.insert(waiter) { complete = false; continue; }
            // JSON escaping can at most double these control-free strings.
            if edges == MAX_EDGES || bytes + overhead + 2 * waiter.len() + 16 >= MAX_BYTES {
                complete = false;
                break;
            }
            edges += 1;
            bytes += 2 * waiter.len() + 16;
            waiting.push(waiter);
        }
        if !waiting.is_empty() {
            bytes += overhead;
            rows.push(json!({"resource":name,"holder":holder,"queue":waiting,"unavailable":unavailable}));
        }
    }
    (rows,complete)
}

#[test]
fn rejects_an_error_and_bounds_queue_edges_without_lease_metadata() {
    assert_eq!(project(Some(CallToolResult::structured_error(json!({"resources":[1]})))),(Vec::new(),false));
    let queue: Vec<_> = (0..220).map(|i| format!("waiter-{i}")).collect();
    let (rows,complete) = project(Some(CallToolResult::structured(json!({
        "resources":[{"resource_ref":"shared","holder":"a","queue":queue,"what":"private","purpose":"private"}]
    }))));
    assert!(!complete);
    assert_eq!(rows[0]["queue"].as_array().unwrap().len(),200);
    assert!(!json!(rows).to_string().contains("private"));
}

#[test]
fn unrepresented_waiting_build_is_not_a_complete_resource_snapshot() {
    let (rows, complete) = project(Some(CallToolResult::structured(json!({
        "resources": [
            {"resource_ref":"build:host/waiting-1","kind":"build","status":"waiting","waiting":"build-host-1"},
            {"resource_ref":"build:host/1","kind":"build","status":"running","holder":"build-host-2"},
            {"resource_ref":"shared","holder":"a","queue":["b"]}
        ]
    }))));
    assert!(!complete);
    assert_eq!(rows, vec![json!({"resource":"shared","holder":"a","queue":["b"],"unavailable":false})]);
}
