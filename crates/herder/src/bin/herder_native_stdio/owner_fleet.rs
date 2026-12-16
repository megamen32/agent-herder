//! Attribute partial fan-out reads to the same protected instance that was queried.
use super::BoundOwner;
use serde_json::{Value, json};

#[test]
fn partial_reads_keep_healthy_owners_but_never_mask_access_denial() {
    for (code, partial) in [
        ("owner_queue_timeout", true),
        ("owner_queue_full", true),
        ("owner_read_timeout", true),
        ("owner_read_cooling_down", true),
        ("source_unavailable", true),
        ("unauthorized", false),
        ("invalid_cursor", false),
    ] {
        assert_eq!(optional_read_error(Some(code)), partial, "{code}");
    }
}

pub(super) fn unavailable_source(binding: &BoundOwner, failure: Option<&Value>) -> Option<Value> {
    let failure = failure?;
    let code = failure["code"].as_str()?;
    if !optional_read_error(Some(code)) {
        return None;
    }
    let mut error = json!({"code":code,"effect":"none","owner":binding.instance.instance_id});
    for key in ["stage", "error", "retry_after_ms"] {
        if let Some(value) = failure.get(key) {
            error[key] = value.clone();
        }
    }
    if let Some(startup_reason) = binding.startup_reason.as_deref() {
        error["reason"] = json!(startup_reason);
    }
    Some(
        json!({"instance_ref":binding.instance.instance_id,"node_ref":binding.instance.node.0,
        "harness":binding.harness,"error":error}),
    )
}

/// A read that failed on one instance must not discard the other instances'
/// data. Every one of these codes means "this source has no verified read
/// result right now", never "the whole fleet is empty".
pub(super) fn optional_read_error(code: Option<&str>) -> bool {
    matches!(
        code,
        Some(
            "node_busy"
                | "owner_queue_full"
                | "owner_queue_timeout"
                | "owner_worker_unavailable"
                | "owner_busy"
                | "owner_read_timeout"
                | "owner_read_cooling_down"
                | "source_unavailable"
                | "session_list_transport"
                | "owner_adapter_unavailable"
                | "scope_busy"
                | "scope_unavailable"
                | "policy_unavailable"
                | "session_unavailable"
                | "session_binding_changed"
        )
    )
}
