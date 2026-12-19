//! Quota recovery waits of unfinished sessions. Rust does not keep the
//! unfinished-session store yet, so a valid request is answered with no wait
//! and an explicit `available:false` instead of a 404.
use axum::{Json, extract::Query, http::StatusCode};
use serde_json::{Value, json};
use std::collections::HashMap;

pub(super) async fn waits(
    Query(query): Query<HashMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    let (status, body) = answer(&query);
    (status, Json(body))
}

pub(super) fn answer(query: &HashMap<String, String>) -> (StatusCode, Value) {
    let present = |key: &str| query.get(key).is_some_and(|v| !v.trim().is_empty());
    if !["harness", "sessionId", "cwd"].iter().all(|k| present(k)) {
        return (
            StatusCode::BAD_REQUEST,
            json!({"error": "harness, sessionId, and cwd are required"}),
        );
    }
    (
        StatusCode::OK,
        json!({"available": false, "reason": "not_ported", "wait": null, "waits": []}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn missing_or_blank_identifiers_are_refused() {
        let cases = [
            (vec![], StatusCode::BAD_REQUEST),
            (
                vec![("harness", "codex"), ("sessionId", "s")],
                StatusCode::BAD_REQUEST,
            ),
            (
                vec![("harness", "codex"), ("sessionId", " "), ("cwd", "/w")],
                StatusCode::BAD_REQUEST,
            ),
            (
                vec![("harness", "codex"), ("sessionId", "s"), ("cwd", "/w")],
                StatusCode::OK,
            ),
        ];
        for (pairs, status) in cases {
            assert_eq!(answer(&query(&pairs)).0, status, "{pairs:?}");
        }
    }

    #[test]
    fn complete_request_has_no_wait_and_says_not_ported() {
        let (_, body) = answer(&query(&[
            ("harness", "codex"),
            ("sessionId", "s"),
            ("cwd", "/w"),
        ]));
        assert_eq!(body["available"], false);
        assert_eq!(body["wait"], Value::Null);
        assert_eq!(body["waits"], json!([]));
    }
}
