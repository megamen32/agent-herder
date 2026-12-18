//! One stderr line per failed native step, so a refused or unknown send leaves a reason in the
//! journal. The page reports short codes only; a CDP failure carries its own message (for
//! example "Another debugger is already attached"). Never the draft, an answer or a handle.

fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(160).collect()
}

/// Only the send path: reads fail routinely (a cache miss, an unmounted tab) and would flood the log.
fn send_step(op: &str) -> bool {
    matches!(op, "baseline" | "fill" | "click" | "receipt" | "picker" | "releaseUpload" | "recover" | "opened" | "open")
}

/// The line for a page-reported error, `None` when the step succeeded.
pub(super) fn page(op: &str, result: &serde_json::Value) -> Option<String> {
    let error = result["error"].as_str().filter(|_| send_step(op))?;
    let mut line = format!("chatgpt native op={} error={}", clean(op), clean(error));
    if let Some(blocker) = result["blocker"].as_str() {
        line.push_str(&format!(" blocker={}", clean(blocker)));
    }
    if let Some(status) = result["status"].as_u64() {
        line.push_str(&format!(" status={status}"));
    }
    Some(line)
}

/// The line for a failed CDP call.
pub(super) fn cdp(op: &str, error: &dyn std::fmt::Debug) -> Option<String> {
    send_step(op).then(|| format!("chatgpt native op={} cdp_error={}", clean(op), clean(&format!("{error:?}"))))
}

#[test]
fn only_codes_and_short_messages_reach_the_journal() {
    use serde_json::json;
    for (result, expected) in [
        (json!({"value": true}), None),
        (json!({"error": "preflight", "blocker": "editor_unavailable"}),
         Some("chatgpt native op=baseline error=preflight blocker=editor_unavailable")),
        (json!({"error": "provider", "status": 429}), Some("chatgpt native op=baseline error=provider status=429")),
        (json!({"error": "bad\nline"}), Some("chatgpt native op=baseline error=badline")),
    ] {
        assert_eq!(page("baseline", &result).as_deref(), expected, "{result}");
    }
    let long = "x".repeat(500);
    assert!(cdp("click", &long).is_some_and(|line| line.len() < 220));
    assert_eq!(cdp("read", &long), None);
    assert_eq!(page("read", &json!({"error": "cache_miss"})), None);
}
