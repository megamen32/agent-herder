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

/// Pure: the ids of the observed messages the index itself holds final (an assistant reply whose evidence says the
/// turn finished). The page names them next to the rows, so a reader without the private evidence still knows.
pub fn final_message_ids(rows: &[ObservedMessage]) -> Vec<String> {
    rows.iter().filter(|row| row.message.is_final).map(|row| row.message.message_id.clone()).collect()
}

/// Internal adapter evidence is consumed before presenting the unchanged legacy page.
pub fn public_page(mut page: Value) -> Value {
    if let Some(fields) = page.as_object_mut() {
        fields.remove("_herder_quota_complete_ascending");
    }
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
mod final_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_reply_with_finished_evidence_is_named_final() {
        let finished = json!({"completionStatus": "finished_successfully", "endTurn": true});
        let rows = [
            json!({"id": "u", "role": "user", "text": "q", "_herder_index": finished}),
            json!({"id": "a1", "role": "assistant", "text": "partial", "_herder_index": {"completionStatus": "in_progress", "endTurn": false}}),
            json!({"id": "a2", "role": "assistant", "text": "no evidence"}),
            json!({"id": "a3", "role": "assistant", "text": "done", "_herder_index": finished}),
        ];
        assert_eq!(final_message_ids(&crate::search::observation::message_observations(&rows)), vec!["a3".to_owned()]);
    }
}
