use axum::http::{HeaderMap,header::HeaderName};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use axum::{Router,body::Bytes,extract::{Path,State},http::StatusCode,response::IntoResponse,routing::post};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use herder_http::primary::Primary;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use serde_json::Value;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::{path::PathBuf,sync::Arc};
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod coderabbit;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use coderabbit::CodeRabbit;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone)]
pub struct HookState {
    pub server: Primary,
    pub github_secret_file: Option<PathBuf>,
    pub coderabbit: Option<Arc<CodeRabbit>>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn router(state: HookState) -> Router {
    Router::new()
        .route("/hooks/{source}", post(receive))
        .with_state(state)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn receive(
    State(state): State<HookState>,
    Path(source): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    if source == "github"
        && !github_signature_valid(state.github_secret_file.as_deref(), &headers, &body)
    {
        return (StatusCode::UNAUTHORIZED, "invalid webhook signature").into_response();
    }
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(_) => return (StatusCode::BAD_REQUEST, "invalid webhook JSON").into_response(),
    };
    if source == "github"
        && headers
            .get("X-GitHub-Event")
            .is_some_and(|event| event == "pull_request_review_comment")
        && let Some(config) = &state.coderabbit
        && let Some(response) = config.receive(&state.server, &headers, &payload).await
    {
        return response;
    }
    let event = serde_json::json!({
        "source": source,
        "event": headers.get("X-GitHub-Event").and_then(|value| value.to_str().ok()),
        "payload": payload,
    });
    let arguments = serde_json::json!({"event": event});
    let request = match herder::mcp::catalog::dispatch("workflow_trigger", arguments) {
        Ok(request) => request,
        Err(_) => return (StatusCode::BAD_REQUEST, "invalid workflow trigger").into_response(),
    };
    match state.server.panel_call(request).await {
        Some(result) if result.is_error != Some(true) => {
            (StatusCode::ACCEPTED, "accepted").into_response()
        }
        Some(_) => (StatusCode::BAD_GATEWAY, "workflow trigger failed").into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            "workflow owner unavailable",
        )
            .into_response(),
    }
}

fn github_signature_valid(
    path: Option<&std::path::Path>,
    headers: &HeaderMap,
    body: &[u8],
) -> bool {
    let Some(path) = path else { return false };
    let Ok(secret) = std::fs::read(path) else {
        return false;
    };
    let Some(signature) = headers
        .get(HeaderName::from_static("x-hub-signature-256"))
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    !secret.is_empty() && herder::workflows::verify_github_signature(&secret, body, signature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_signature_uses_sha256_header() {
        let directory = tempfile::tempdir().unwrap();
        let secret_file = directory.path().join("secret");
        std::fs::write(&secret_file, b"secret").unwrap();
        let body = br#"{"action":"completed"}"#;
        let signature = "sha256=d72a2de7c93675b47d8c0c26e9958efbf19f6ea07b3eaa253a9fa1050bbd29f5";
        let headers = HeaderMap::from_iter([(
            HeaderName::from_static("x-hub-signature-256"),
            signature.parse().unwrap(),
        )]);
        assert!(github_signature_valid(Some(&secret_file), &headers, body));
    }
}
