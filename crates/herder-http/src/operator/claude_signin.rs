//! Sign a Claude profile in from the owner's web page. Mounted inside the
//! owner cabinet; changes come only from the owner's own browser page, never
//! from an agent: no MCP tool calls this. Bodies are never echoed or logged.
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    middleware::from_fn_with_state,
    routing::{get, post},
};
use crate::{oauth::OAuthService, panel::human_question_owner};
use herder::adapters::claude::signin::{self, CodeError, Signins, StartError};
use serde_json::{Value, json};
use std::sync::Arc;

type Reply = (StatusCode, Json<Value>);

fn reply(status: StatusCode, error: &str) -> Reply {
    (status, Json(json!({"ok": false, "error": error})))
}

/// Pure: a change request came from the owner's page in a browser. A browser
/// always sends `Sec-Fetch-Site`; scripts of other sites and agents' HTTP
/// clients do not send `same-origin`, and an OpenCode caller is an agent.
pub(super) fn from_owner_page(headers: &HeaderMap) -> bool {
    headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) == Some("same-origin")
        && !headers.contains_key("x-opencode-session")
}

/// Pure: the fields of a request body, or `None` for anything else.
fn fields(body: &[u8]) -> Option<(String, Option<String>)> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let id = value.get("id")?.as_str()?.to_owned();
    let code = match value.get("code") {
        None => None,
        Some(code) => Some(code.as_str()?.to_owned()),
    };
    Some((id, code))
}

async fn list(State(signins): State<Arc<Signins>>) -> Reply {
    let dirs = signin::known_dirs();
    let now = chrono::Utc::now().timestamp_millis();
    // The last figures only; an unreadable journal shows none.
    let journal = herder::application::limit_resets::journal::path()
        .and_then(|path| herder::application::limit_resets::journal::load(&path).ok())
        .unwrap_or_default();
    let profiles = signin::profiles(&signins, &dirs, &journal, now);
    (StatusCode::OK, Json(json!({"ok": true, "now": now, "profiles": profiles})))
}

fn target(headers: &HeaderMap, body: &[u8]) -> Result<(std::path::PathBuf, Option<String>), Reply> {
    if !from_owner_page(headers) {
        return Err(reply(StatusCode::FORBIDDEN, "Войти можно только со своей страницы пастуха"));
    }
    let (id, code) = fields(body).ok_or_else(|| reply(StatusCode::BAD_REQUEST, "Непонятный запрос"))?;
    let dirs = signin::known_dirs();
    let dir = signin::find_dir(&dirs, &id).ok_or_else(|| reply(StatusCode::NOT_FOUND, "Такого профиля нет"))?;
    Ok((dir.to_owned(), code))
}

async fn start(State(signins): State<Arc<Signins>>, headers: HeaderMap, body: Bytes) -> Reply {
    let (dir, _) = match target(&headers, &body) {
        Ok(found) => found,
        Err(refused) => return refused,
    };
    match signins.start(&dir) {
        Ok(()) => (StatusCode::OK, Json(json!({"ok": true}))),
        Err(StartError::Busy) => reply(StatusCode::CONFLICT, "Вход для этого профиля уже идёт"),
        Err(StartError::Spawn) => reply(StatusCode::INTERNAL_SERVER_ERROR, "Не удалось запустить Claude Code"),
    }
}

async fn code(State(signins): State<Arc<Signins>>, headers: HeaderMap, body: Bytes) -> Reply {
    let (dir, code) = match target(&headers, &body) {
        Ok(found) => found,
        Err(refused) => return refused,
    };
    let Some(code) = code else { return reply(StatusCode::BAD_REQUEST, "Нет кода") };
    match signins.send_code(&dir, &code).await {
        Ok(()) => (StatusCode::OK, Json(json!({"ok": true}))),
        Err(CodeError::BadCode) => reply(StatusCode::BAD_REQUEST, "Код вставлен не целиком или с пробелами"),
        Err(CodeError::NotWaiting) => reply(StatusCode::CONFLICT, "Вход сейчас не ждёт кода"),
    }
}

async fn cancel(State(signins): State<Arc<Signins>>, headers: HeaderMap, body: Bytes) -> Reply {
    match target(&headers, &body) {
        Ok((dir, _)) => {
            signins.cancel(&dir);
            (StatusCode::OK, Json(json!({"ok": true})))
        }
        Err(refused) => refused,
    }
}

/// Changes also need the owner's own web sign-in: the headers above can be
/// written by any client, a delegated reader or a tool's token among them.
pub(super) fn routes(signins: Arc<Signins>, sso: Option<Arc<OAuthService>>) -> Router {
    let changes = Router::new()
        .route("/api/settings/claude-signin/start", post(start))
        .route("/api/settings/claude-signin/code", post(code))
        .route("/api/settings/claude-signin/cancel", post(cancel));
    let changes = match sso {
        Some(sso) => changes.route_layer(from_fn_with_state(sso, human_question_owner)),
        None => changes,
    };
    changes.route("/api/settings/claude-signin", get(list)).with_state(signins)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn only_the_owners_browser_page_may_change() {
        let mut headers = HeaderMap::new();
        assert!(!from_owner_page(&headers), "an HTTP client without browser headers");
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!from_owner_page(&headers));
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        assert!(from_owner_page(&headers));
        headers.insert("x-opencode-session", HeaderValue::from_static("s"));
        assert!(!from_owner_page(&headers), "an agent's session");
    }

    #[test]
    fn a_body_names_a_profile_and_maybe_a_code() {
        assert_eq!(fields(br#"{"id":".claude"}"#), Some((".claude".into(), None)));
        assert_eq!(fields(br#"{"id":".claude","code":"c"}"#), Some((".claude".into(), Some("c".into()))));
        assert_eq!(fields(br#"{"id":".claude","code":5}"#), None);
        assert_eq!(fields(b"not json"), None);
    }

    #[tokio::test]
    async fn headers_of_a_browser_do_not_replace_the_owners_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let sso = Arc::new(OAuthService::new(
            dir.path().join("oauth.json"),
            "https://agent.example".into(),
            "https://agent.example/mcp".into(),
        ));
        let app = routes(Signins::new(signin::Settings::from_env()), Some(sso));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api/settings/claude-signin", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for change in ["start", "code", "cancel"] {
            let response = client.post(format!("{base}/{change}")).header("sec-fetch-site", "same-origin")
                .body(r#"{"id":"no-such-profile","code":"c"}"#).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{change}");
        }
        server.abort();
    }

    /// A live page for pictures and a hand check: the real routes, the built
    /// web UI and whatever `claude` HERDER_CLAUDE_WEB_CLI names (a fake one).
    #[tokio::test]
    #[ignore = "serves until killed; run by hand with HERDER_SIGNIN_DEMO_WEB and _PORT"]
    async fn demo_server() {
        let web = std::env::var("HERDER_SIGNIN_DEMO_WEB").unwrap();
        let port = std::env::var("HERDER_SIGNIN_DEMO_PORT").unwrap();
        let app = routes(Signins::new(herder::adapters::claude::signin::Settings::from_env()), None)
            .fallback_service(tower_http::services::ServeDir::new(web));
        let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{port}")).await.unwrap();
        axum::serve(listener, app).await.unwrap();
    }
}
