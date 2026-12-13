use serde_json::Value;
pub(super) fn merge_events(saved: &[Value], incoming: &[Value]) -> Vec<Value> {
    let mut merged = saved.to_vec();
    for event in incoming {
        let exists = event.get("key").and_then(Value::as_str).map_or_else(
            || merged.contains(event),
            |key| merged.iter().any(|saved| saved.get("key").and_then(Value::as_str) == Some(key)),
        );
        if !exists { merged.push(event.clone()); }
    }
    merged
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn merges_keyed_events_once_without_dropping_unkeyed_events() {
        let saved = [json!({"key":"a","value":1}), json!({"value":2})];
        let incoming = [json!({"key":"a","value":9}), json!({"key":"b","value":3})];
        assert_eq!(merge_events(&saved, &incoming), [saved[0].clone(), saved[1].clone(), incoming[1].clone()]);
        assert_eq!(merge_events(&saved, &saved), saved);
        assert!(merge_events(&[], &[]).is_empty());
    }
}
