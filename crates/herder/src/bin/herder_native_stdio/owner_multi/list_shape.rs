use super::*;

/// Caller-requested trimming of a `sessions list` answer.
pub(super) struct ListShape {
    pub(super) limit: Option<usize>,
    pub(super) status: Option<String>,
    pub(super) children_now: Option<u64>,
}

impl ListShape {
    pub(super) fn apply(&self, response: CallToolResponse) -> CallToolResponse {
        let CallToolResponse::Complete(result) = response else {
            return response;
        };
        if result.is_error == Some(true) {
            return result.into();
        }
        let Some(mut value) = result.structured_content.clone() else {
            return result.into();
        };
        let Some(rows) = value.get_mut("sessions").and_then(Value::as_array_mut) else {
            return result.into();
        };
        if let Some(status) = &self.status {
            rows.retain(|row| row.get("status").and_then(Value::as_str) == Some(status));
        }
        let matched = rows.len();
        rows.sort_by_key(|row| std::cmp::Reverse(activity_ms(row)));
        if let Some(limit) = self.limit {
            rows.truncate(limit);
        }
        let shown = rows.len();
        let children = self.children_now.map(|now| {
            herder::application::session_children::annotate(
                rows,
                now,
                herder::application::session_children::STALLED_AFTER_MS,
            )
        });
        value["matched"] = json!(matched);
        if let Some(children) = children {
            value["children"] = children;
        }
        if shown < matched {
            value["omitted"] = json!(matched - shown);
        }
        CallToolResult::structured(value).into()
    }
}

/// Last activity as epoch ms: adapters report a number or an RFC 3339 string.
pub(super) fn activity_ms(row: &Value) -> i64 {
    match row.get("lastActivity") {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(s)) => chrono::DateTime::parse_from_rfc3339(s)
            .map(|t| t.timestamp_millis())
            .unwrap_or(0),
        _ => 0,
    }
}
