use super::*;

/// OpenCode turn reads are newest first. Only native timestamps prove a reorder;
/// an un-timestamped projection keeps its provider order unchanged.
pub fn chronological_observations(rows: &mut [ObservedMessage]) {
    if rows.iter().all(|row| row.message.timestamp_ms.is_some()) {
        rows.sort_by(|left, right| {
            left.message
                .timestamp_ms
                .cmp(&right.message.timestamp_ms)
                .then_with(|| left.message.message_id.cmp(&right.message.message_id))
        });
    }
}

pub(super) fn native_fields(row: &Value) -> Cow<'_, Value> {
    let value = row.get("payload").unwrap_or(row);
    let Some(metadata) = value["_herder_index"].as_object() else {
        return Cow::Borrowed(value);
    };
    let mut value = value.clone();
    for key in ["phase", "completionStatus", "endTurn", "finished_at"] {
        if let Some(field) = metadata.get(key) {
            value[key] = field.clone();
        }
    }
    Cow::Owned(value)
}

/// Pure: the ids of the assistant messages of a page whose own evidence says the turn finished. The evidence
/// (`_herder_index`) is private and leaves the public page; a reader that cannot ask for it (an ask waiting on a
/// chat that has no tab of ours) learns only which replies are final, never the evidence itself.
pub fn ended_message_ids(page: &Value) -> Vec<String> {
    page["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["role"] == "assistant")
        .filter(|row| {
            let evidence = native_fields(row);
            evidence["completionStatus"] == "finished_successfully" && evidence["endTurn"] == true
        })
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect()
}

/// Internal adapter evidence is consumed before presenting the unchanged legacy page.
pub fn public_page(mut page: Value) -> Value {
    if let Some(rows) = page["messages"].as_array_mut() {
        for row in rows {
            if let Some(row) = row.as_object_mut() {
                row.remove("_herder_index");
            }
        }
    }
    page
}

pub(super) fn text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| {
                if part.is_string() {
                    part.as_str()
                } else if part["type"]
                    .as_str()
                    .is_none_or(|kind| matches!(kind, "text" | "input_text" | "output_text"))
                {
                    part["text"].as_str()
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => text(
            value
                .get("parts")
                .or_else(|| value.get("text"))
                .unwrap_or(&Value::Null),
        ),
        _ => String::new(),
    }
}

pub(super) fn timestamp(value: &Value) -> Option<String> {
    if let Some(value) = value.as_str() {
        return chrono::DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|value| value.to_rfc3339());
    }
    let number = value.as_f64()?;
    if !number.is_finite() {
        return None;
    }
    let millis = if number.abs() < 100_000_000_000.0 {
        number * 1000.0
    } else {
        number
    };
    chrono::DateTime::from_timestamp_millis(millis as i64).map(|value| value.to_rfc3339())
}

pub(super) fn message_time(value: &Value, row: &Value) -> Option<i64> {
    value["timestamp_ms"]
        .as_i64()
        .or_else(|| {
            timestamp(&value["timestamp"])
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                .map(|value| value.timestamp_millis())
        })
        .or_else(|| {
            value["time"]["created"]
                .as_f64()
                .or_else(|| value["info"]["time"]["created"].as_f64())
                .or_else(|| value["created"].as_f64())
                .filter(|value| value.is_finite())
                .map(|value| value as i64)
        })
        .or_else(|| {
            value["create_time"]
                .as_f64()
                .or_else(|| value["createdAt"].as_f64())
                .filter(|value| value.is_finite())
                .map(|value| (value * 1000.0) as i64)
        })
        .or_else(|| {
            timestamp(&row["timestamp"])
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                .map(|value| value.timestamp_millis())
        })
}

#[cfg(test)]
mod ended_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn table_only_a_finished_assistant_reply_is_named_ended() {
        let page = |evidence: Value, role: &str| json!({"messages": [{"id": "m", "role": role, "text": "x", "_herder_index": evidence}]});
        for (evidence, role, expected) in [
            (json!({"completionStatus": "finished_successfully", "endTurn": true}), "assistant", vec!["m"]),
            (json!({"completionStatus": "finished_successfully", "endTurn": true}), "user", vec![]),
            (json!({"completionStatus": "in_progress", "endTurn": true}), "assistant", vec![]),
            (json!({"completionStatus": "finished_successfully", "endTurn": false}), "assistant", vec![]),
            (json!({"completionStatus": "finished_successfully"}), "assistant", vec![]),
            (Value::Null, "assistant", vec![]),
        ] {
            assert_eq!(ended_message_ids(&page(evidence.clone(), role)), expected, "{evidence} {role}");
        }
        assert!(ended_message_ids(&json!({"messages": "x"})).is_empty());
    }
}
