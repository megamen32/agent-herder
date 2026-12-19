//! `/api/session-autocompact`: the auto-compact settings the web UI reads. The
//! compact runner (old `src/autocontinue/auto-compact.ts`) has no Rust backend,
//! so GET answers the default settings with `available: false` and no harnesses
//! to pick, and PUT refuses with 503 rather than store settings no runner applies.
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

const UNAVAILABLE: &str = "Автокомпакт недоступен на этом сервере.";

fn view() -> Value {
    json!({
        "settings": {
            "enabled": false,
            "harnesses": ["zcode"],
            "idleSeconds": 45,
            "maxAgeSeconds": 300,
            "minContextPercent": 35,
            "minHumanMessages": 5,
            "maxPerHour": 6,
        },
        "supportedHarnesses": [],
        "operations": [],
        "available": false,
    })
}

fn refusal() -> (StatusCode, Value) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error": UNAVAILABLE}),
    )
}

pub(super) async fn get() -> Response {
    (StatusCode::OK, Json(view())).into_response()
}

pub(super) async fn put() -> Response {
    let (status, body) = refusal();
    (status, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_offers_no_harness_and_is_marked_unavailable() {
        let body = view();
        assert_eq!(body["available"], false);
        assert_eq!(body["supportedHarnesses"], json!([]));
        assert_eq!(body["settings"]["enabled"], false);
    }

    #[test]
    fn put_is_refused_with_a_message_the_page_shows() {
        let (status, body) = refusal();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"], UNAVAILABLE);
    }
}
