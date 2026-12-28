use axum::{
    extract::{FromRequestParts, Request},
    http::{HeaderValue, request::Parts},
    middleware::Next,
    response::Response,
};
use serde_json::json;

const REQUEST_ID_HEADER: &str = "x-herder-request-id";

#[derive(Clone)]
pub struct RequestId(String);

impl RequestId {
    pub(crate) fn new() -> Self {
        Self(uuid::Uuid::new_v4().simple().to_string())
    }

    pub fn from_request(request: &Request) -> Self {
        request
            .extensions()
            .get::<Self>()
            .cloned()
            .unwrap_or_else(Self::new)
    }

    pub fn respond(
        &self,
        mode: &'static str,
        (step, route): (&'static str, &'static str),
        reason: &'static str,
        client_id: Option<&str>,
        response: Response,
    ) -> Response {
        let mut event = json!({
            "request_id": self.0, "mode": mode, "step": step, "route": route,
            "status": response.status().as_u16(), "reason": reason,
        });
        if let Some(id) = client_id.filter(|id| is_public_client_id(id)) {
            event["client_id"] = json!(id);
        }
        herder::application::log_queue::line(format!("herder-http auth_trace {event}"));
        response
    }
}

impl<S: Send + Sync> FromRequestParts<S> for RequestId {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<Self>()
            .cloned()
            .unwrap_or_else(Self::new))
    }
}

pub async fn request_id(mut request: Request, next: Next) -> Response {
    if !matches!(
        request.uri().path(),
        "/mcp"
            | "/oauth/register"
            | "/oauth/authorize"
            | "/oauth/consent"
            | "/oauth/token"
            | "/oauth/revoke"
    ) {
        return next.run(request).await;
    }
    let id = RequestId::new();
    request.extensions_mut().insert(id.clone());
    let mut response = next.run(request).await;
    if let Ok(value) = HeaderValue::from_str(&id.0) {
        response.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    response
}

// Both registries issue this public ID format. Do not log arbitrary input
// submitted in client_id, or the synthetic client name of local grants.
fn is_public_client_id(value: &str) -> bool {
    value.strip_prefix("ahc_").is_some_and(|suffix| {
        suffix.len() == 43
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

pub fn looks_like_placeholder(value: &str) -> bool {
    let Some(variable) = value.strip_prefix('$') else {
        return false;
    };
    let name = variable
        .strip_prefix('{')
        .and_then(|v| v.strip_suffix('}'))
        .unwrap_or(variable);
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_header_value_keeps_only_safe_short_text() {
        for (value, expected) in [
            (Some("python-httpx/0.27"), "python-httpx/0.27"),
            (Some(&"a".repeat(500)), &"a".repeat(60)),
            (Some("bad\n\"quoted\""), "badquoted"),
            (None, "none"),
            (Some(""), "none"),
        ] {
            assert_eq!(clean(value), expected);
        }
    }

    #[test]
    fn origin_host_is_reduced_without_path_or_query() {
        assert_eq!(
            clean_origin_host(Some("https://foreign.example:443/path?q=secret")),
            "foreign.example:443"
        );
        assert_eq!(clean_origin_host(None), "none");
    }

    #[test]
    fn only_a_public_client_id_can_be_logged() {
        assert!(is_public_client_id(&format!(
            "ahc_{}",
            "a_-1".repeat(10) + "abc"
        )));
        for value in [
            "local-token",
            "127.0.0.1",
            "user@example.test",
            "ahc_\n",
            &"a".repeat(43),
            &format!("ahc_{}", "a".repeat(44)),
        ] {
            assert!(!is_public_client_id(value));
        }
    }
}
