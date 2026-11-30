//! Attribute partial fan-out reads to the same protected instance that was queried.
use super::BoundOwner;
use serde_json::{Value, json};

pub(super) fn unavailable_source(binding: &BoundOwner, reason: &str) -> Value {
    json!({"instance_ref":binding.instance.instance_id,"node_ref":binding.instance.node.0,
        "harness":binding.harness,"error":{"code":reason,"effect":"none"}})
}

pub(super) fn optional_read_error(code: Option<&str>) -> bool {
    matches!(
        code,
        Some(
            "node_busy"
                | "owner_busy"
                | "owner_read_timeout"
                | "owner_read_cooling_down"
                | "source_unavailable"
                | "owner_adapter_unavailable"
        )
    )
}
