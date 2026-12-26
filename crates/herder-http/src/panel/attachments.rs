//! Composer attachments and voice input: `POST /api/session-images`,
//! `POST /api/session-files`, their `GET` by content hash, and
//! `POST /api/composer/transcription`. Handlers read the request, call the pure
//! rules in `upload` and `transcription`, and touch the store or the chat at
//! the edge.
mod owner;
mod store;
mod transcription;
mod upload;

use super::*;
use axum::{
    body::{Body, to_bytes},
    http::header::{self, HeaderName},
    response::IntoResponse,
};
use herder::domain::attachment::InlineAttachment;
use owner::{Capabilities, DeliveryLimits, Scope};
use std::path::PathBuf;
use store::SaveError;
use upload::Kind;
#[derive(Clone)]
pub(super) struct Directory(pub Option<PathBuf>);
pub(super) fn directory() -> Directory {
    Directory(store::directory())
}

/// Neither an opened chat, an upload nor a send may wait for a slow machine.
const LOOKUP: std::time::Duration = std::time::Duration::from_secs(2);

/// `None` = the owner has not answered in time.
async fn capabilities(panel: &Panel, scope: &Scope) -> Option<(Capabilities, bool)> {
    let answer = panel.call("discover_instances", json!({"node_ref":scope.host}));
    let answer = tokio::time::timeout(LOOKUP, answer).await.ok()?;
    Some(answer.map_or_else(|_| (Capabilities::default(), false), |v| {
        (Capabilities::declared(scope, &v), owner::session_declaration_supported(scope, &v))
    }))
}
pub(super) async fn detail_view(panel: &Panel, harness: &str, id: &str, mapping: &Value, session: &Value) -> Value {
    let Some(scope) = Scope::verified(&panel.host, harness, id, mapping) else {
        return json!({"available":false,"reason":"unverified_owner"});
    };
    if session["id"] != scope.session {
        return json!({"available":false,"reason":"unverified_owner"});
    }
    let known = capabilities(panel, &scope).await;
    if let Some(declaration) = session.pointer("/meta/attachmentDelivery") {
        // Only an answer can disprove the chat's own declaration, a slow machine cannot.
        if known.is_none_or(|(_, supported)| supported) {
            return DeliveryLimits::merge(Capabilities::default(), Some(declaration)).view(&scope);
        }
        return Capabilities::default().view(&scope);
    }
    if known.is_some_and(|(_, supported)| supported) { return Capabilities::default().view(&scope); }
    owner::detail(&scope, known.map(|(caps, _)| caps))
}
/// Explicit attachments only: recheck the exact current owner's read-only declaration.
/// A known legacy instance needs no extra context read. An unanswered discovery
/// cannot identify the declared protocol, so verify the context before using legacy fallback.
async fn action_limits(panel: &Panel, scope: &Scope) -> DeliveryLimits {
    let known = capabilities(panel, scope).await;
    let legacy = owner::assumed(known.map(|(caps, _)| caps));
    if known.is_some_and(|(_, supported)| !supported) {
        return legacy.into();
    }
    let answer = tokio::time::timeout(LOOKUP, panel.call("session_context", json!({"session_ref":scope.session_ref}))).await;
    let Ok(Ok(context)) = answer else { return Capabilities::default().into(); };
    if !scope.matches_context(&context) { return Capabilities::default().into(); }
    if let Some(declaration) = context.get("attachment_delivery") {
        return DeliveryLimits::merge(legacy, Some(declaration));
    }
    if known.is_none() { legacy.into() } else { Capabilities::default().into() }
}
fn refused(code: &str, message: &str) -> Error {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":message,"code":code,"effect":"none"})),
    )
}
pub(super) fn validate_ids(ids: Option<&[String]>) -> Result<Option<&[String]>, Error> {
    match owner::admission(ids) {
        owner::Admission::Text => Ok(None),
        owner::Admission::Files(ids) => Ok(Some(ids)),
        owner::Admission::Invalid => Err(refused(
            "attachment_invalid",
            "Прикрепите файл заново; допустимо до 16 вложений.",
        )),
    }
}
pub(super) async fn resolve_files(
    panel: &Panel,
    harness: &str,
    id: &str,
    mapping: &Value,
    dir: Directory,
    ids: &[String],
) -> Result<Vec<InlineAttachment>, Error> {
    let scope = Scope::verified(&panel.host, harness, id, mapping)
        .ok_or_else(|| refused("attachment_reattach", "Прикрепите файл заново."))?;
    let caps = action_limits(panel, &scope).await;
    if !(caps.kinds.file || caps.kinds.image) {
        return Err(refused(
            "attachment_unavailable",
            "Передача вложений недоступна для выбранной сессии.",
        ));
    }
    let dir = dir
        .0
        .ok_or_else(|| refused("attachment_reattach", "Прикрепите файл заново."))?;
    let ids = ids.to_vec();
    tokio::task::spawn_blocking(move || store::delivery(&dir, &ids, &scope, caps))
        .await
        .map_err(|_| refused("attachment_reattach", "Прикрепите файл заново."))?
        .map_err(|e| match e {
            owner::DeliveryError::TooLarge => {
                refused("attachment_too_large", "Вложения: до 2 МБ суммарно.")
            }
            owner::DeliveryError::Unsupported => refused(
                "attachment_unavailable",
                "Передача вложений недоступна для выбранной сессии.",
            ),
            owner::DeliveryError::Reattach => {
                refused("attachment_reattach", "Прикрепите файл заново.")
            }
        })
}

const STORE_UNAVAILABLE: &str = "Хранилище недоступно.";
const SAVE_FAILED: &str = "Не удалось сохранить файл.";
const STORE_FULL: &str = "Хранилище изображений заполнено.";

pub(super) fn routes() -> Router<Panel> {
    Router::new()
        .route("/api/session-images", post(upload_image))
        .route("/api/session-files", post(upload_file))
        .route("/api/session-images/{sha256}", get(serve))
        .route("/api/session-files/{sha256}", get(serve))
        .route("/api/composer/transcription", post(transcribe))
}

async fn upload_image(
    State(panel): State<Panel>,
    axum::Extension(dir): axum::Extension<Directory>,
    request: Request,
) -> Result<Json<Value>, Error> {
    upload(&panel, dir, Kind::Image, request.into_body()).await
}

async fn upload_file(
    State(panel): State<Panel>,
    axum::Extension(dir): axum::Extension<Directory>,
    request: Request,
) -> Result<Json<Value>, Error> {
    upload(&panel, dir, Kind::File, request.into_body()).await
}

async fn upload(
    panel: &Panel,
    dir: Directory,
    kind: Kind,
    body: Body,
) -> Result<Json<Value>, Error> {
    let bytes = to_bytes(body, kind.body_limit())
        .await
        .map_err(|_| error(StatusCode::PAYLOAD_TOO_LARGE, "Вложения: до 2 МБ суммарно."))?;
    let request = upload::parse_request(&bytes, kind)
        .map_err(|message| error(StatusCode::BAD_REQUEST, message))?;
    let body: Value = serde_json::from_slice(&bytes)
        .map_err(|_| error(StatusCode::BAD_REQUEST, kind.invalid_body()))?;
    let host = body["hostId"]
        .as_str()
        .filter(|h| !h.trim().is_empty())
        .ok_or_else(|| {
            refused(
                "attachment_reattach",
                "Прикрепите файл заново: неизвестен адрес сессии.",
            )
        })?;
    let (panel, mapping) = panel
        .target(&request.harness, Some(host), &request.session_id)
        .await
        .map_err(chat_error)?;
    let scope = Scope::verified(&panel.host, &request.harness, &request.session_id, &mapping)
        .filter(|scope| scope.matches_upload(&body))
        .ok_or_else(|| refused("attachment_reattach", "Прикрепите файл заново."))?;
    let caps = action_limits(&panel, &scope).await;
    if !caps.kinds.accepts(kind) {
        return Err(refused(
            "attachment_unavailable",
            "Передача вложений недоступна для выбранной сессии.",
        ));
    }
    let upload = upload::prepare_bound(kind, request, scope)
        .map_err(|message| error(StatusCode::BAD_REQUEST, message))?;
    if upload.bytes.len() > caps.max_bytes {
        return Err(refused("attachment_too_large", "Вложение превышает лимит выбранной сессии."));
    }
    let dir = dir
        .0
        .ok_or(error(StatusCode::INTERNAL_SERVER_ERROR, STORE_UNAVAILABLE))?;
    let saved = tokio::task::spawn_blocking(move || store::save(&dir, &upload))
        .await
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, SAVE_FAILED))?;
    saved.map(Json).map_err(|failure| match failure {
        SaveError::Full => error(StatusCode::BAD_REQUEST, STORE_FULL),
        SaveError::Io => error(StatusCode::INTERNAL_SERVER_ERROR, SAVE_FAILED),
    })
}

/// A chat the store cannot confirm is reported as such, not as a server error.
fn chat_error((status, _): Error) -> Error {
    if status == StatusCode::NOT_FOUND {
        error(status, "Чат не найден.")
    } else {
        error(status, "Не удалось проверить чат.")
    }
}

async fn serve(
    Path(sha256): Path<String>,
    axum::Extension(dir): axum::Extension<Directory>,
) -> Response {
    let found = match dir.0 {
        Some(dir) => tokio::task::spawn_blocking(move || store::content(&dir, &sha256))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    match found {
        Some((bytes, mime)) => (
            [
                (header::CONTENT_TYPE, mime),
                (header::CACHE_CONTROL, "private, max-age=86400".to_owned()),
                (
                    HeaderName::from_static("x-content-type-options"),
                    "nosniff".to_owned(),
                ),
            ],
            bytes,
        )
            .into_response(),
        None => error(StatusCode::NOT_FOUND, "Изображение не найдено.").into_response(),
    }
}

async fn transcribe(request: Request) -> Response {
    let outcome = match transcription::config_from_env() {
        None => Err(transcription::Failure {
            status: 503,
            message: transcription::NOT_CONFIGURED,
        }),
        Some(config) => run_transcription(&config, request).await,
    };
    let headers = [
        (header::CACHE_CONTROL, "no-store"),
        (HeaderName::from_static("x-content-type-options"), "nosniff"),
    ];
    match outcome {
        Ok(text) => (headers, Json(json!({"text": text}))).into_response(),
        Err(failure) => (
            StatusCode::from_u16(failure.status).unwrap_or(StatusCode::BAD_GATEWAY),
            headers,
            Json(json!({"error": failure.message})),
        )
            .into_response(),
    }
}

async fn run_transcription(
    config: &transcription::Config,
    request: Request,
) -> Result<String, transcription::Failure> {
    let (parts, body) = request.into_parts();
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    let boundary = transcription::boundary(content_type)?;
    let body = to_bytes(body, transcription::MAX_REQUEST_BYTES)
        .await
        .map_err(|_| transcription::Failure {
            status: 413,
            message: "Запрос превышает допустимый размер.",
        })?;
    let audio = transcription::parse_audio(&boundary, &body)?;
    transcription::transcribe(config, audio).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_errors_keep_only_the_not_found_status_meaning() {
        let (status, _) = chat_error((StatusCode::NOT_FOUND, Json(json!({}))));
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = chat_error((StatusCode::CONFLICT, Json(json!({}))));
        assert_eq!(status, StatusCode::CONFLICT);
    }
}
