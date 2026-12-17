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

#[test]
fn partial_reads_keep_healthy_owners_but_never_mask_access_denial() {
    for (code, partial) in [
        ("owner_queue_timeout", true),
        ("owner_queue_full", true),
        ("owner_read_timeout", true),
        ("owner_read_cooling_down", true),
        ("source_unavailable", true),
        ("scope_unavailable", true),
        ("unauthorized", false),
        ("invalid_cursor", false),
    ] {
        assert_eq!(optional_read_error(Some(code)), partial, "{code}");
    }
}

pub(super) fn unavailable_source(binding: &BoundOwner, failure: Option<&Value>) -> Option<Value> {
    source(
        &binding.instance.instance_id,
        &binding.instance.node.0,
        &binding.harness,
        binding.startup_reason.as_deref(),
        failure,
    )
}

fn source(
    owner: &str,
    node: &str,
    harness: &str,
    startup: Option<&str>,
    failure: Option<&Value>,
) -> Option<Value> {
    let failure = failure?;
    let code = failure["code"].as_str()?;
    if !optional_read_error(Some(code)) {
        return None;
    }
    let mut error = json!({"code":code,"effect":"none","owner":owner});
    for key in ["stage", "error", "retry_after_ms"] {
        if let Some(value) = failure.get(key) {
            error[key] = value.clone();
        }
    }
    if let Some(startup_reason) = startup {
        error["reason"] = json!(startup_reason);
    }
    Some(json!({"instance_ref":owner,"node_ref":node,"harness":harness,"error":error}))
}

pub(super) fn snapshot_sources(sources: &[Value]) -> Vec<Value> {
    let mut stable = sources.to_vec();
    for item in &mut stable {
        if let Some(error) = item.get_mut("error").and_then(Value::as_object_mut) {
            error.remove("retry_after_ms");
        }
    }
    stable
}

#[test]
fn owner_is_trusted_and_only_delay_is_excluded_from_cursor() {
    let make = |failure: Option<&Value>| source("a", "node", "chatgpt", Some("offline"), failure);
    for invalid in [
        None,
        Some(json!({})),
        Some(json!({"code":1})),
        Some(json!({"code":"unauthorized"})),
    ] {
        assert_eq!(make(invalid.as_ref()), None);
    }
    let a = make(Some(&json!({"code":"owner_read_cooling_down","owner":"fake","stage":"owner","error":"cooling_down","retry_after_ms":500}))).unwrap();
    assert_eq!(
        a,
        json!({"instance_ref":"a","node_ref":"node","harness":"chatgpt","error":{
        "owner":"a","code":"owner_read_cooling_down","effect":"none","stage":"owner","error":"cooling_down","retry_after_ms":500,"reason":"offline"}})
    );
    let mut b = a.clone();
    b["error"]["retry_after_ms"] = json!(100);
    let snapshot = snapshot_sources(&[a]);
    assert_eq!(snapshot, snapshot_sources(std::slice::from_ref(&b)));
    b["error"]["stage"] = json!("rpc");
    assert_ne!(snapshot, snapshot_sources(&[b]));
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
