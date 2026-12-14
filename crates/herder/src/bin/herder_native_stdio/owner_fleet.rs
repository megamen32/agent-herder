//! Attribute partial fan-out reads to the same protected instance that was queried.
use super::BoundOwner;
use serde_json::{Value, json};

pub(super) fn unavailable_source(binding: &BoundOwner, reason: &str) -> Value {
    let mut error = json!({"code":reason,"effect":"none"});
    if let Some(startup_reason) = binding.startup_reason.as_deref() {
        error["reason"] = json!(startup_reason);
    }
    json!({"instance_ref":binding.instance.instance_id,"node_ref":binding.instance.node.0,
        "harness":binding.harness,"error":error})
}

/// A read that failed on one instance must not discard the other instances'
/// data. Every one of these codes means "this source has no verified read
/// result right now", never "the whole fleet is empty".
pub(super) fn optional_read_error(code: Option<&str>) -> bool {
    matches!(
        code,
        Some(
            "node_busy"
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
