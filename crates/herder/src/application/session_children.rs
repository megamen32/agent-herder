//! What each child session is doing now, for `session_list` with `parent`.
//! Pure: rows and the current time come in, an activity value comes out.
use serde_json::{Value, json};

/// A running child with no observed activity for this long is stalled.
pub const STALLED_AFTER_MS: u64 = 30 * 60 * 1000;
const DOING_BUDGET: usize = 160;

/// The states in the order a parent should look at them.
const STATES: [&str; 7] = [
    "needs_permission",
    "failed",
    "stalled",
    "working",
    "stopped",
    "done",
    "unknown",
];

/// Unix milliseconds from a listing timestamp: a number or an RFC 3339 string.
pub fn activity_ms(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().filter(|v| *v >= 0.0).map(|v| v as u64)),
        Value::String(s) => chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .and_then(|t| u64::try_from(t.timestamp_millis()).ok()),
        _ => None,
    }
}

/// One child's state, age and last words, from a `session_list` row.
pub fn activity(row: &Value, now_ms: u64, stalled_after_ms: u64) -> Value {
    let last = activity_ms(&row["lastActivity"]);
    let age_ms = last.map(|t| now_ms.saturating_sub(t));
    let status = row["status"].as_str().unwrap_or("unknown");
    let permission = row["native"]["needsPermission"] == true || row["needsPermission"] == true;
    let stopped = row["human_stop"]["held"] == true;
    let state = if permission {
        "needs_permission"
    } else if stopped {
        "stopped"
    } else {
        match status {
            "failed" | "error" => "failed",
            "running" | "busy" | "active" | "in_progress" => {
                if age_ms.is_some_and(|age| age >= stalled_after_ms) {
                    "stalled"
                } else {
                    "working"
                }
            }
            "stopped" | "interrupted" | "cancelled" => "stopped",
            "completed" | "idle" | "done" => "done",
            _ => "unknown",
        }
    };
    let doing = row["lastAssistant"]
        .as_str()
        .or_else(|| row["title"].as_str())
        .map(|text| crate::application::scoped_stop::watchlist::excerpt(text.trim(), DOING_BUDGET));
    json!({
        "state": state,
        "attention": matches!(state, "needs_permission" | "failed" | "stalled"),
        "ageSeconds": age_ms.map(|age| age / 1000),
        "doing": doing,
    })
}

/// Adds `activity` to every row and returns the parent's summary.
pub fn annotate(rows: &mut [Value], now_ms: u64, stalled_after_ms: u64) -> Value {
    let mut counts = serde_json::Map::new();
    let mut attention = Vec::new();
    for (index, row) in rows.iter_mut().enumerate() {
        let value = activity(row, now_ms, stalled_after_ms);
        let state = value["state"].as_str().unwrap_or("unknown").to_owned();
        if value["attention"] == true {
            attention.push(index);
        }
        let count = counts.get(&state).and_then(Value::as_u64).unwrap_or(0);
        counts.insert(state, json!(count + 1));
        if let Some(object) = row.as_object_mut() {
            object.insert("activity".into(), value);
        }
    }
    json!({"text": summary_text(rows.len(), &counts), "counts": counts, "attention": attention})
}

fn summary_text(total: usize, counts: &serde_json::Map<String, Value>) -> String {
    let parts: Vec<String> = STATES
        .iter()
        .filter_map(|state| counts.get(*state).and_then(Value::as_u64).map(|n| format!("{state} {n}")))
        .collect();
    if parts.is_empty() {
        format!("{total} children")
    } else {
        format!("{total} children: {}", parts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 10 * 60 * 60 * 1000;
    const STALL: u64 = STALLED_AFTER_MS;

    #[test]
    fn timestamps_accept_numbers_and_rfc3339() {
        let cases = [
            (json!(1_700_000_000_000u64), Some(1_700_000_000_000)),
            (json!("2026-12-15T18:50:54.505Z"), Some(1_797_360_654_505)),
            (json!("not a time"), None),
            (json!(-5), None),
            (Value::Null, None),
        ];
        for (value, expected) in cases {
            assert_eq!(activity_ms(&value), expected, "{value}");
        }
    }

    #[test]
    fn state_follows_status_age_permission_and_stop() {
        let fresh = NOW - 60_000;
        let old = NOW - STALL;
        let cases = [
            (json!({"status":"running","lastActivity":fresh}), "working", false),
            (json!({"status":"running","lastActivity":old}), "stalled", true),
            (json!({"status":"running"}), "working", false),
            (json!({"status":"failed","lastActivity":fresh}), "failed", true),
            (json!({"status":"idle","lastActivity":old}), "done", false),
            (json!({"status":"completed"}), "done", false),
            (json!({"status":"interrupted"}), "stopped", false),
            (json!({"status":"weird"}), "unknown", false),
            (json!({"status":"running","native":{"needsPermission":true}}), "needs_permission", true),
            (json!({"status":"running","human_stop":{"held":true}}), "stopped", false),
        ];
        for (row, state, attention) in cases {
            let value = activity(&row, NOW, STALL);
            assert_eq!(value["state"], state, "{row}");
            assert_eq!(value["attention"], attention, "{row}");
        }
    }

    #[test]
    fn doing_prefers_last_answer_then_title_and_is_bounded() {
        let long = "x".repeat(500);
        let cases = [
            (json!({"lastAssistant":" Готово \n","title":"t"}), Some("Готово".to_owned())),
            (json!({"lastAssistant":null,"title":"Fix tests"}), Some("Fix tests".to_owned())),
            (json!({}), None),
        ];
        for (row, expected) in cases {
            assert_eq!(activity(&row, NOW, STALL)["doing"].as_str().map(str::to_owned), expected);
        }
        let bounded = activity(&json!({"lastAssistant":long}), NOW, STALL);
        assert!(bounded["doing"].as_str().unwrap().len() <= DOING_BUDGET);
    }

    #[test]
    fn age_is_seconds_since_last_activity() {
        let value = activity(&json!({"status":"idle","lastActivity":NOW - 90_500}), NOW, STALL);
        assert_eq!(value["ageSeconds"], 90);
        assert_eq!(activity(&json!({}), NOW, STALL)["ageSeconds"], Value::Null);
    }

    #[test]
    fn annotate_counts_states_and_indexes_attention() {
        let mut rows = vec![
            json!({"status":"running","lastActivity":NOW}),
            json!({"status":"failed"}),
            json!({"status":"idle"}),
            json!({"status":"running","lastActivity":NOW - STALL}),
        ];
        let summary = annotate(&mut rows, NOW, STALL);
        assert_eq!(summary["text"], "4 children: failed 1, stalled 1, working 1, done 1");
        assert_eq!(summary["attention"], json!([1, 3]));
        assert_eq!(rows[0]["activity"]["state"], "working");
        assert_eq!(annotate(&mut [], NOW, STALL)["text"], "0 children");
    }
}
