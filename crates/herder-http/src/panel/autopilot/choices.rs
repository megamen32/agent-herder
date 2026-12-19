//! The pending autopilot choices (`choices.json`) the UI lists and the validation of
//! a selection. Pure. Resuming the agent on a selection has no Rust backend yet, so
//! the handler answers that part as unavailable.
use serde_json::{Value, json};

const RETENTION_MS: i64 = 24 * 60 * 60 * 1_000;
const LIMIT: usize = 100;
const SELECT_REQUIRED: &str = "request_id and choice_id are required";

pub(super) fn empty_file() -> Value {
    json!({"version": 1, "requests": []})
}

pub(super) fn valid_file(file: &Value) -> bool {
    file["version"].as_u64() == Some(1) && file["requests"].is_array()
}

/// The pending choices created in the last day, newest first, in the UI's card shape.
pub(super) fn view(file: &Value, now_ms: i64) -> Value {
    let mut pending: Vec<(i64, Value)> = file["requests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|record| record["status"].as_str() == Some("pending"))
        .filter_map(|record| {
            let created = record["createdAt"]
                .as_str()
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())?
                .timestamp_millis();
            (created >= now_ms - RETENTION_MS).then(|| (created, card(record)))
        })
        .collect();
    pending.sort_by(|left, right| right.0.cmp(&left.0));
    let choices: Vec<Value> = pending.into_iter().take(LIMIT).map(|(_, card)| card).collect();
    json!({"choices": choices})
}

fn card(record: &Value) -> Value {
    let harness = record["harness"].as_str().unwrap_or("codex");
    let choices: Vec<Value> = record["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|choice| json!({"choiceId": choice["choiceId"], "label": choice["label"]}))
        .collect();
    json!({
        "requestId": record["requestId"],
        "sessionId": record["sessionId"],
        "harness": harness,
        "cwd": record["cwd"],
        "status": record["status"],
        "createdAt": record["createdAt"],
        "choices": choices,
    })
}

/// The body of `POST /api/autopilot/choices/select`: a UUID request and a non-empty choice.
pub(super) fn select_request(body: &Value) -> Result<(String, String), &'static str> {
    let request = body["request_id"]
        .as_str()
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .ok_or(SELECT_REQUIRED)?;
    let choice = body["choice_id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or(SELECT_REQUIRED)?;
    Ok((request.to_owned(), choice.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_798_000_000_000;

    fn record(status: &str, created: &str) -> Value {
        json!({"requestId": "r", "sessionId": "s", "harness": "hermes", "cwd": "/w", "status": status,
            "createdAt": created, "choices": [{"choiceId": "a", "label": "A", "nextGoal": "secret"}]})
    }

    #[test]
    fn view_keeps_recent_pending_records_only() {
        let fresh = chrono::DateTime::from_timestamp_millis(NOW - 1_000).unwrap().to_rfc3339();
        let stale = chrono::DateTime::from_timestamp_millis(NOW - RETENTION_MS - 1_000).unwrap().to_rfc3339();
        let file = json!({"version": 1, "requests": [
            record("pending", &fresh),
            record("pending", &stale),
            record("claimed", &fresh),
            record("pending", "not a time"),
        ]});
        let body = view(&file, NOW);
        let cards = body["choices"].as_array().unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0]["harness"], "hermes");
        assert_eq!(cards[0]["choices"], json!([{"choiceId": "a", "label": "A"}]), "nextGoal is not projected");
    }

    #[test]
    fn view_defaults_the_harness_to_codex_and_lists_newest_first() {
        let older = chrono::DateTime::from_timestamp_millis(NOW - 5_000).unwrap().to_rfc3339();
        let newer = chrono::DateTime::from_timestamp_millis(NOW - 1_000).unwrap().to_rfc3339();
        let mut old = record("pending", &older);
        old.as_object_mut().unwrap().remove("harness");
        let file = json!({"version": 1, "requests": [old, record("pending", &newer)]});
        let cards = view(&file, NOW)["choices"].as_array().unwrap().clone();
        assert_eq!(cards[0]["harness"], "hermes");
        assert_eq!(cards[1]["harness"], "codex");
    }

    #[test]
    fn select_request_requires_uuid_and_non_empty_choice() {
        let id = "6f1d2c9e-6f1d-4c9e-8f1d-2c9e6f1d2c9e";
        assert_eq!(select_request(&json!({"request_id": id, "choice_id": " a "})), Ok((id.to_owned(), "a".to_owned())));
        for body in [
            json!({"request_id": "nope", "choice_id": "a"}),
            json!({"request_id": id, "choice_id": "  "}),
            json!({"request_id": id}),
        ] {
            assert_eq!(select_request(&body), Err(SELECT_REQUIRED), "{body}");
        }
    }
}
