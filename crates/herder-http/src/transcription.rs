//! Shared OpenAI-compatible audio transcription.
//!
//! The configuration is deliberately read for every transcription.  A channel
//! directory contains `transcription.json`; changing it therefore needs no
//! herder restart and no second configuration path.
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::sleep;

const MIB: usize = 1024 * 1024;
pub const MAX_AUDIO_BYTES: usize = 25 * MIB;
pub const MAX_REQUEST_BYTES: usize = MAX_AUDIO_BYTES + 64 * 1024;
const MAX_KEY_BYTES: usize = 64 * 1024;
const MAX_TEXT_BYTES: usize = 500_000;
const RETRY_WINDOW: Duration = Duration::from_secs(120);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const RETRY_DELAYS: [Duration; 6] = [
    Duration::from_millis(100),
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

pub const NOT_CONFIGURED: &str = "Транскрипция не настроена.";
const CONFIG_INVALID: &str =
    "Файл transcription.json настроен неверно: укажите endpoint и проверьте key_file.";
const KEY_INVALID: &str = "Не удалось прочитать ключ транскрипции: файл должен иметь права 0600.";
const UNAVAILABLE: &str =
    "Сервис распознавания сейчас недоступен: проверьте endpoint и доступ к серверу.";
const TIMEOUT: &str =
    "Распознавание не завершилось за отведённое время: проверьте сервер транскрипции.";
const BAD_FORM: &str = "Отправьте аудиозапись через поле audio.";
const READ_FAILED: &str = "Не удалось прочитать аудиозапись.";
const ONE_FIELD: &str = "Нужно передать один аудиофайл в поле audio.";

#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub status: u16,
    pub message: &'static str,
}

fn fail(status: u16, message: &'static str) -> Failure {
    Failure { status, message }
}

#[derive(Debug, Deserialize)]
struct FileSettings {
    endpoint: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    key_file: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Config {
    pub endpoint: String,
    pub model: String,
    pub key: Option<String>,
}

/// Reads and validates `transcription.json` and its optional 0600 key file.
pub fn load_config(channels: &Path) -> Result<Option<Config>, Failure> {
    let path = channels.join("transcription.json");
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(fail(503, CONFIG_INVALID)),
    };
    let settings: FileSettings =
        serde_json::from_slice(&bytes).map_err(|_| fail(503, CONFIG_INVALID))?;
    let endpoint = settings.endpoint.trim().to_owned();
    if endpoint.is_empty() {
        return Err(fail(503, CONFIG_INVALID));
    }
    let model = settings
        .model
        .as_deref()
        .unwrap_or("whisper-1")
        .trim()
        .to_owned();
    if model.is_empty() {
        return Err(fail(503, CONFIG_INVALID));
    }
    let key = match settings.key_file {
        None => None,
        Some(path) => {
            let metadata = fs::metadata(&path).map_err(|_| fail(503, KEY_INVALID))?;
            if !path.is_absolute()
                || !metadata.is_file()
                || metadata.permissions().mode() & 0o7777 != 0o600
            {
                return Err(fail(503, KEY_INVALID));
            }
            let bytes = fs::read(&path).map_err(|_| fail(503, KEY_INVALID))?;
            if bytes.len() > MAX_KEY_BYTES {
                return Err(fail(503, KEY_INVALID));
            }
            let key = std::str::from_utf8(&bytes)
                .map_err(|_| fail(503, KEY_INVALID))?
                .trim()
                .to_owned();
            Some(
                (!key.is_empty())
                    .then_some(key)
                    .ok_or(fail(503, KEY_INVALID))?,
            )
        }
    };
    Ok(Some(Config {
        endpoint,
        model,
        key,
    }))
}

pub fn load_from_environment() -> Result<Config, Failure> {
    let channels = std::env::var_os("AGENT_HERDER_CHANNEL_DIR").ok_or(fail(503, NOT_CONFIGURED))?;
    load_config(Path::new(&channels))?.ok_or(fail(503, NOT_CONFIGURED))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Audio {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}
impl Audio {
    pub fn file_name(&self) -> &'static str {
        match self.mime {
            "audio/webm" => "recording.webm",
            "audio/mp4" | "video/mp4" => "recording.mp4",
            "audio/mpeg" => "recording.mp3",
            "audio/ogg" => "recording.ogg",
            _ => "recording.wav",
        }
    }
}

pub fn boundary(content_type: Option<&str>) -> Result<String, Failure> {
    let raw = content_type.ok_or(fail(415, BAD_FORM))?;
    let mut params = raw.split(';');
    let essence = params.next().unwrap_or("").trim().to_ascii_lowercase();
    if essence != "multipart/form-data" {
        return Err(fail(415, BAD_FORM));
    }
    params
        .map(str::trim)
        .find_map(|param| param.strip_prefix("boundary="))
        .map(|value| value.trim_matches('"').to_owned())
        .filter(|value| !value.is_empty())
        .ok_or(fail(400, READ_FAILED))
}

pub fn normalize_audio_mime(raw: &str) -> Option<&'static str> {
    let lowered = raw.to_ascii_lowercase();
    let mut parts = lowered.split(';').map(str::trim);
    let essence = parts.next().unwrap_or("");
    match essence {
        "audio/webm" => {
            let codecs_ok = parts
                .filter_map(|part| part.strip_prefix("codecs="))
                .all(|codec| codec.trim_matches(|c| c == '"' || c == '\'') == "opus");
            codecs_ok.then_some("audio/webm")
        }
        "audio/mp4" => Some("audio/mp4"),
        "audio/ogg" | "audio/opus" => Some("audio/ogg"),
        "audio/wav" | "audio/x-wav" => Some("audio/wav"),
        _ => None,
    }
}

#[derive(Debug)]
struct Part {
    name: Option<String>,
    has_filename: bool,
    content_type: String,
    bytes: Vec<u8>,
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| offset + from)
}

fn parse_part(headers: &[u8], bytes: Vec<u8>) -> Part {
    let text = String::from_utf8_lossy(headers);
    let mut part = Part {
        name: None,
        has_filename: false,
        content_type: String::new(),
        bytes,
    };
    for line in text.split("\r\n") {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "content-disposition" => {
                for param in value.split(';').map(str::trim) {
                    if let Some(name) = param.strip_prefix("name=") {
                        part.name = Some(name.trim_matches('"').to_owned());
                    } else if param.starts_with("filename=") {
                        part.has_filename = true;
                    }
                }
            }
            "content-type" => part.content_type = value.trim().to_owned(),
            _ => {}
        }
    }
    part
}

/// Splits a multipart body into its parts; `None` when the framing is broken.
fn split_parts(boundary: &str, body: &[u8]) -> Option<Vec<Part>> {
    let delimiter = format!("--{boundary}").into_bytes();
    let next_delimiter = [b"\r\n".as_slice(), delimiter.as_slice()].concat();
    let mut position = find(body, &delimiter, 0)?;
    let mut parts = Vec::new();
    loop {
        let after = position + delimiter.len();
        if body.get(after..after + 2) == Some(&b"--"[..]) {
            return Some(parts);
        }
        if body.get(after..after + 2) != Some(&b"\r\n"[..]) {
            return None;
        }
        let header_end = find(body, b"\r\n\r\n", after)?;
        let headers = body.get(after + 2..header_end)?;
        let content_start = header_end + 4;
        let content_end = find(body, &next_delimiter, content_start)?;
        parts.push(parse_part(
            headers,
            body[content_start..content_end].to_vec(),
        ));
        position = content_end + 2;
    }
}

const FIELD_ERROR: Failure = Failure {
    status: 400,
    message: ONE_FIELD,
};

/// The one `audio` file of the request, checked for size and audio type.
pub fn parse_audio(boundary: &str, body: &[u8]) -> Result<Audio, Failure> {
    let parts = split_parts(boundary, body).ok_or(fail(400, READ_FAILED))?;
    let Ok([part]) = <[Part; 1]>::try_from(parts) else {
        return Err(FIELD_ERROR);
    };
    if part.name.as_deref() != Some("audio") || !part.has_filename {
        return Err(FIELD_ERROR);
    }
    if part.bytes.is_empty() {
        return Err(fail(400, "Аудиозапись пуста."));
    }
    if part.bytes.len() > MAX_AUDIO_BYTES {
        return Err(fail(413, "Аудиозапись превышает лимит 25 МиБ."));
    }
    let mime = normalize_audio_mime(&part.content_type).ok_or(fail(
        415,
        "Поддерживаются записи WebM/Opus, OGG/Opus, MP4/AAC и WAV.",
    ))?;
    Ok(Audio {
        bytes: part.bytes,
        mime,
    })
}

/// Builds the multipart body accepted by OpenAI-compatible transcription APIs.
pub fn whisper_form(boundary: &str, config: &Config, audio: &Audio) -> Vec<u8> {
    let mut form = Vec::new();
    for (name, value) in [
        ("model", config.model.as_str()),
        ("response_format", "json"),
    ] {
        let part = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        );
        form.extend_from_slice(part.as_bytes());
    }
    let file_head = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n", audio.file_name(), audio.mime);
    form.extend_from_slice(file_head.as_bytes());
    form.extend_from_slice(&audio.bytes);
    form.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    form
}

/// Maps a completed upstream response to a transcript or a user-facing error.
pub fn read_whisper(status: u16, body: &[u8]) -> Result<String, Failure> {
    match status {
        200..=299 => {}
        429 | 500..=599 => {
            return Err(fail(
                503,
                "Сервис распознавания временно занят: повторите попытку позже.",
            ))
        }
        _ => {
            return Err(fail(
                502,
                "Сервис распознавания не смог обработать запись: проверьте model и формат аудио.",
            ))
        }
    }
    let text = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| value.get("text")?.as_str().map(str::to_owned))
        .ok_or(fail(
            502,
            "Сервис распознавания вернул некорректный ответ: проверьте его совместимость.",
        ))?;
    let text = text.trim().to_owned();
    if text.is_empty() {
        return Err(fail(
            422,
            "В записи не удалось распознать речь: отправьте голосовое сообщение ещё раз.",
        ));
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(fail(
            502,
            "Сервис вернул слишком большой текст: проверьте его настройку.",
        ));
    }
    Ok(text)
}

fn retry_delay(attempt: usize, remaining: Duration) -> Option<Duration> {
    let delay = RETRY_DELAYS[attempt.min(RETRY_DELAYS.len() - 1)].min(remaining);
    (delay > Duration::ZERO).then_some(delay)
}

/// Transcribes one audio item using a config already read for this use.
pub async fn transcribe_with_config(config: &Config, audio: Audio) -> Result<String, Failure> {
    let boundary = uuid::Uuid::new_v4().simple().to_string();
    let body = whisper_form(&boundary, config, &audio);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| fail(503, UNAVAILABLE))?;
    let started = tokio::time::Instant::now();
    let mut attempt = 0;
    loop {
        let mut request = client
            .post(&config.endpoint)
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(REQUEST_TIMEOUT)
            .body(body.clone())
            .build()
            .map_err(|_| fail(503, UNAVAILABLE))?;
        if let Some(key) = config.key.as_deref() {
            let value = reqwest::header::HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| fail(503, CONFIG_INVALID))?;
            request
                .headers_mut()
                .insert(reqwest::header::AUTHORIZATION, value);
        }
        let response = client.execute(request).await;
        match response {
            Ok(response)
                if response.status().as_u16() == 429 || response.status().is_server_error() =>
            {
                if let Some(delay) = retry_delay(
                    attempt,
                    RETRY_WINDOW
                        .saturating_sub(tokio::time::Instant::now().duration_since(started)),
                ) {
                    attempt += 1;
                    sleep(delay).await;
                    continue;
                }
                return Err(fail(503, UNAVAILABLE));
            }
            Ok(response) => {
                let status = response.status().as_u16();
                let bytes = response.bytes().await.map_err(|_| fail(503, UNAVAILABLE))?;
                return read_whisper(status, &bytes);
            }
            Err(error) if error.is_timeout() => {
                if let Some(delay) = retry_delay(
                    attempt,
                    RETRY_WINDOW
                        .saturating_sub(tokio::time::Instant::now().duration_since(started)),
                ) {
                    attempt += 1;
                    sleep(delay).await;
                    continue;
                }
                return Err(fail(504, TIMEOUT));
            }
            Err(_) => {
                if let Some(delay) = retry_delay(
                    attempt,
                    RETRY_WINDOW
                        .saturating_sub(tokio::time::Instant::now().duration_since(started)),
                ) {
                    attempt += 1;
                    sleep(delay).await;
                    continue;
                }
                return Err(fail(503, UNAVAILABLE));
            }
        }
    }
}

/// Reads current settings on every call, then sends audio to that server.
pub async fn transcribe_in(channels: &Path, audio: Audio) -> Result<String, Failure> {
    let config = load_config(channels)?.ok_or(fail(503, NOT_CONFIGURED))?;
    transcribe_with_config(&config, audio).await
}

pub async fn transcribe(audio: Audio) -> Result<String, Failure> {
    let channels = std::env::var_os("AGENT_HERDER_CHANNEL_DIR").ok_or(fail(503, NOT_CONFIGURED))?;
    transcribe_in(Path::new(&channels), audio).await
}

#[cfg(test)]
#[path = "transcription_tests.rs"]
mod tests;
