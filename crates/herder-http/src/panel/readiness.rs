use super::{Arc, Deserialize, Next, Request, Response, State, StatusCode, json, workflow_owner};
use crate::oauth::{OAuthService, OWNER_SSO_CHECK};
use axum::{
    http::{HeaderValue, header},
    response::IntoResponse,
};
use std::time::Duration;

#[cfg(test)]
mod tests;

pub(super) const PATH: &str = "/api/rag/qdrant-ready";
const SITE: &str = "https://agent.bezrabotnyi.com";
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

fn destination(check: &str) -> Option<String> {
    let port = check
        .strip_prefix("http://127.0.0.1:")?
        .strip_suffix("/check")?
        .parse::<std::num::NonZeroU16>()
        .ok()?;
    Some(format!("http://127.0.0.1:{port}/service-grants/verify"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    allowed: bool,
    subject: String,
    grant_id: String,
    audience: String,
    method: String,
    path: String,
}

fn approved(body: &[u8], owner: &str) -> bool {
    let Ok(g) = serde_json::from_slice::<Grant>(body) else {
        return false;
    };
    let Some(name) = g.subject.strip_prefix("service:") else {
        return false;
    };
    g.allowed
        && g.audience == SITE
        && g.method == "GET"
        && g.path == PATH
        && g.subject != owner
        && !g.grant_id.trim().is_empty()
        && (1..=64).contains(&name.len())
        && name.bytes().enumerate().all(|(i, b)| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || (i > 0 && b"._-".contains(&b))
        })
}

fn credential(request: &Request, issuer: &str) -> Result<Option<HeaderValue>, StatusCode> {
    let headers = request.headers();
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let token = value
        .to_str()
        .ok()
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(StatusCode::BAD_REQUEST)?;
    if values.next().is_some()
        || headers.contains_key(header::COOKIE)
        || token.is_empty()
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if issuer != SITE
        || request.method() != "GET"
        || request.uri().path() != PATH
        || request.uri().query().is_some()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut value = value.clone();
    value.set_sensitive(true);
    Ok(Some(value))
}

async fn verify(value: HeaderValue, owner: &str) -> Result<(), StatusCode> {
    let check =
        std::env::var("AGENT_HERDER_SSO_CHECK_URL").unwrap_or_else(|_| OWNER_SSO_CHECK.into());
    let url = destination(&check).ok_or(UNAVAILABLE)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|_| UNAVAILABLE)?;
    let mut reply = client
        .post(url)
        .header(header::AUTHORIZATION, value)
        .json(&json!({"audience":SITE,"method":"GET","path":PATH}))
        .send()
        .await
        .map_err(|_| UNAVAILABLE)?;
    match reply.status() {
        StatusCode::OK => (),
        code @ (StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => {
            return Err(code);
        }
        _ => return Err(UNAVAILABLE),
    }
    let mut body = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(|_| UNAVAILABLE)? {
        if body.len() + chunk.len() > 4096 {
            return Err(UNAVAILABLE);
        }
        body.extend_from_slice(&chunk);
    }
    approved(&body, owner).then_some(()).ok_or(UNAVAILABLE)
}

pub(super) async fn guard(
    state: State<Arc<OAuthService>>,
    mut request: Request,
    next: Next,
) -> Response {
    let mut response = match credential(&request, state.issuer()) {
        Ok(None) => workflow_owner(state, request, next).await,
        Err(code) => code.into_response(),
        Ok(Some(value)) => match verify(value, &state.owner_subject().await).await {
            Ok(()) => {
                request.headers_mut().remove(header::AUTHORIZATION);
                next.run(request).await
            }
            Err(code) => code.into_response(),
        },
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
