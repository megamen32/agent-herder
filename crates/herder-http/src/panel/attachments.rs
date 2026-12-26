//! Composer attachments and voice input: `POST /api/session-images`,
//! `POST /api/session-files`, their `GET` by content hash, and
//! `POST /api/composer/transcription`. Handlers read the request, call the pure
//! rules in `upload` and `transcription`, and touch the store or the chat at
//! the edge.
pub(super) mod store;
mod transcription;
mod upload;

use super::*;
use axum::{
    body::{Body, to_bytes},
    http::header::{self, HeaderName},
    response::IntoResponse,
};
use store::SaveError;
use upload::Kind;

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
    request: Request,
) -> Result<Json<Value>, Error> {
    upload(&panel, Kind::Image, request.into_body()).await
}

async fn upload_file(State(panel): State<Panel>, request: Request) -> Result<Json<Value>, Error> {
    upload(&panel, Kind::File, request.into_body()).await
}

async fn upload(panel: &Panel, kind: Kind, body: Body) -> Result<Json<Value>, Error> {
    let bytes = to_bytes(body, kind.body_limit())
        .await
        .map_err(|_| error(StatusCode::PAYLOAD_TOO_LARGE, kind.too_large()))?;
    let request = upload::parse_request(&bytes, kind)
        .map_err(|message| error(StatusCode::BAD_REQUEST, message))?;
    panel
        .target(&request.harness, None, &request.session_id)
        .await
        .map_err(chat_error)?;
    let upload = upload::prepare(kind, request)
        .map_err(|message| error(StatusCode::BAD_REQUEST, message))?;
    let dir = store::directory().ok_or(error(StatusCode::INTERNAL_SERVER_ERROR, STORE_UNAVAILABLE))?;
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

async fn serve(Path(sha256): Path<String>) -> Response {
    let found = match store::directory() {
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
