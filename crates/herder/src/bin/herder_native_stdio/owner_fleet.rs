//! Attribute partial fan-out reads to the same protected instance that was queried.
use super::BoundOwner;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};

pub(super) fn offset(cursor: &Value, snapshot: &str, total: usize) -> Option<usize> {
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor.as_str().filter(|s| s.len() <= 4096)?)
        .ok()?;
    let (saved, offset): (String, usize) = serde_json::from_slice(&bytes).ok()?;
    (saved == snapshot && offset > 0 && offset < total && offset.is_multiple_of(50))
        .then_some(offset)
}

#[test]
fn cursor_requires_the_same_snapshot_and_valid_page() {
    let cursor = json!(URL_SAFE_NO_PAD.encode(br#"["a",50]"#));
    assert_eq!(offset(&cursor, "a", 51), Some(50));
    assert_eq!(offset(&cursor, "b", 51), None);
    assert_eq!(offset(&cursor, "a", 50), None);
}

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
