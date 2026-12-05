use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header::HeaderName},
    response::IntoResponse,
    routing::post,
};
use herder::application::scoped_stop::mcp_task_server::ScopedTaskServer;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc};

#[derive(Clone)]
pub struct HookState {
    pub server: Arc<ScopedTaskServer>,
    pub github_secret_file: Option<PathBuf>,
}

pub fn router(state: HookState) -> Router {
    Router::new()
        .route("/hooks/{source}", post(receive))
        .with_state(state)
}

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
    let event = serde_json::json!({
        "source": source,
        "event": headers.get("X-GitHub-Event").and_then(|value| value.to_str().ok()),
        "payload": payload,
    });
    let arguments = serde_json::json!({"action":"trigger", "event": event});
    let request = match herder::mcp::catalog::dispatch("workflow", arguments) {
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
    let expected = format!(
        "sha256={}",
        Sha256::new()
            .chain_update(secret)
            .chain_update(body)
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    signature.as_bytes().len() == expected.len()
        && signature
            .as_bytes()
            .iter()
            .zip(expected.as_bytes())
            .fold(0u8, |diff, (left, right)| diff | (left ^ right))
            == 0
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
        let digest = Sha256::new()
            .chain_update(b"secret")
            .chain_update(body)
            .finalize();
        let signature = format!(
            "sha256={}",
            digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        let headers = HeaderMap::from_iter([(
            HeaderName::from_static("x-hub-signature-256"),
            signature.parse().unwrap(),
        )]);
        assert!(github_signature_valid(Some(&secret_file), &headers, body));
    }
}
