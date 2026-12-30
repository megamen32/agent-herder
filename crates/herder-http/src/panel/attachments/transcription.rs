//! `POST /api/composer/transcription`: a voice note becomes text. Parsing,
//! limits and upstream classification are pure. The effects are two: `sss-run`
//! hands the Whisper token to a `cat` on stdin (the token never leaves this
//! process), and one HTTPS request to the configured endpoint.
use super::super::*;
use std::{process::Stdio, time::Duration};
use tokio::process::Command;

const MIB: usize = 1024 * 1024;
pub const MAX_AUDIO_BYTES: usize = 25 * MIB;
pub const MAX_REQUEST_BYTES: usize = MAX_AUDIO_BYTES + 64 * 1024;
const MAX_TOKEN_BYTES: usize = 64 * 1024;
const MAX_TEXT_BYTES: usize = 500_000;
const SECRET_TIMEOUT: Duration = Duration::from_secs(30);
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(300);

pub const NOT_CONFIGURED: &str = "Транскрипция не настроена.";
const UNAVAILABLE: &str = "Сервис распознавания сейчас недоступен.";
const BAD_FORM: &str = "Отправьте аудиозапись через поле audio.";
const READ_FAILED: &str = "Не удалось прочитать аудиозапись.";
const ONE_FIELD: &str = "Нужно передать один аудиофайл в поле audio.";

/// An outcome the composer shows as its error text.
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub status: u16,
    pub message: &'static str,
}

fn fail(status: u16, message: &'static str) -> Failure {
    Failure { status, message }
}

/// Where the token comes from, which endpoint takes the audio.
#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    pub sss_run: String,
    pub secret: String,
    pub endpoint: String,
}

/// Configured only when all three settings are present and non-empty.
pub fn config_from(
    sss_run: Option<String>,
    secret: Option<String>,
    endpoint: Option<String>,
) -> Option<Config> {
    let present = |value: Option<String>| {
        value
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    Some(Config {
        sss_run: present(sss_run)?,
        secret: present(secret)?,
        endpoint: present(endpoint)?,
    })
}

/// The values the old TS server used, so voice input works without new env.
fn default_settings(home: Option<String>) -> [Option<String>; 3] {
    [
        home.map(|h| format!("{h}/.local/bin/sss-run")),
        Some("whisper.bezrabotnyi.com".to_owned()),
        Some("https://whisper.bezrabotnyi.com/v1/audio/transcriptions".to_owned()),
    ]
}

pub fn config_from_env() -> Option<Config> {
    let [sss, secret, endpoint] = default_settings(std::env::var("HOME").ok());
    config_from(
        std::env::var("AGENT_HERDER_SSS_RUN").ok().or(sss),
        std::env::var("AGENT_HERDER_WHISPER_SECRET").ok().or(secret),
        std::env::var("AGENT_HERDER_WHISPER_ENDPOINT").ok().or(endpoint),
    )
}

#[test]
fn defaults_match_the_old_server() {
    let [sss, secret, endpoint] = default_settings(Some("/home/u".into()));
    assert_eq!(sss.as_deref(), Some("/home/u/.local/bin/sss-run"));
    assert_eq!(secret.as_deref(), Some("whisper.bezrabotnyi.com"));
    assert!(endpoint.unwrap().ends_with("/v1/audio/transcriptions"));
    assert_eq!(default_settings(None)[0], None);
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
            "audio/mp4" => "recording.m4a",
            "audio/ogg" => "recording.ogg",
            _ => "recording.wav",
        }
    }
}

/// The boundary of a `multipart/form-data` request, if the type is right.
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
        parts.push(parse_part(headers, body[content_start..content_end].to_vec()));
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

/// The multipart form the Whisper endpoint expects: model, format and file.
pub fn whisper_form(boundary: &str, audio: &Audio) -> Vec<u8> {
    let mut form = Vec::new();
    for (name, value) in [("model", "whisper-1"), ("response_format", "json")] {
        let part = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        );
        form.extend_from_slice(part.as_bytes());
    }
    let file_head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
        audio.file_name(),
        audio.mime
    );
    form.extend_from_slice(file_head.as_bytes());
    form.extend_from_slice(&audio.bytes);
    form.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    form
}

/// The token `sss-run` printed: one secret line, no control characters.
pub fn parse_token(output: &[u8]) -> Option<String> {
    if output.len() > MAX_TOKEN_BYTES {
        return None;
    }
    let token = std::str::from_utf8(output).ok()?.trim();
    (!token.is_empty() && !token.contains(['\r', '\n', '\0'])).then(|| token.to_owned())
}

/// The text of a Whisper answer, or the composer error it maps to.
pub fn read_whisper(status: u16, body: &[u8]) -> Result<String, Failure> {
    match status {
        200..=299 => {}
        429 | 500..=599 => return Err(fail(503, "Сервис распознавания временно занят.")),
        _ => return Err(fail(502, "Сервис распознавания не смог обработать запись.")),
    }
    let text = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| value.get("text")?.as_str().map(str::to_owned))
        .ok_or(fail(502, "Сервис распознавания вернул некорректный ответ."))?;
    let text = text.trim().to_owned();
    if text.is_empty() {
        return Err(fail(422, "В записи не удалось распознать речь."));
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(fail(502, "Сервис вернул слишком большой текст."));
    }
    Ok(text)
}

async fn fetch_token(config: &Config) -> Result<String, Failure> {
    let run = Command::new(&config.sss_run)
        .arg(&config.secret)
        .args(["--", "cat"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(SECRET_TIMEOUT, run)
        .await
        .map_err(|_| fail(503, UNAVAILABLE))?
        .map_err(|_| fail(503, UNAVAILABLE))?;
    if !output.status.success() {
        return Err(fail(503, UNAVAILABLE));
    }
    parse_token(&output.stdout).ok_or(fail(503, UNAVAILABLE))
}

/// Sends the audio upstream. Dropping this future cancels the request.
pub async fn transcribe(config: &Config, audio: Audio) -> Result<String, Failure> {
    let token = fetch_token(config).await?;
    let boundary = uuid::Uuid::new_v4().simple().to_string();
    let body = whisper_form(&boundary, &audio);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| fail(503, UNAVAILABLE))?;
    let response = client
        .post(&config.endpoint)
        .bearer_auth(token)
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(UPSTREAM_TIMEOUT)
        .body(body)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                fail(504, "Распознавание не завершилось за отведённое время.")
            } else {
                fail(503, UNAVAILABLE)
            }
        })?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(|_| fail(503, UNAVAILABLE))?;
    read_whisper(status, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn multipart(boundary: &str, name: &str, filename: Option<&str>, content_type: &str, data: &[u8]) -> Vec<u8> {
        let file = filename.map(|f| format!("; filename=\"{f}\"")).unwrap_or_default();
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"{file}\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        body
    }

    #[test]
    fn config_needs_all_three_settings() {
        let full = |v: &str| Some(v.to_owned());
        assert_eq!(
            config_from(full("/bin/sss"), full("whisper"), full("https://w/x")),
            Some(Config {
                sss_run: "/bin/sss".into(),
                secret: "whisper".into(),
                endpoint: "https://w/x".into(),
            })
        );
        assert_eq!(config_from(None, full("s"), full("e")), None);
        assert_eq!(config_from(full("p"), full("  "), full("e")), None);
        assert_eq!(config_from(full("p"), full("s"), None), None);
    }

    #[test]
    fn boundary_comes_from_a_multipart_content_type() {
        let cases = [
            (Some("multipart/form-data; boundary=abc"), Ok("abc")),
            (Some("Multipart/Form-Data; boundary=\"q1\""), Ok("q1")),
            (Some("application/json"), Err(BAD_FORM)),
            (None, Err(BAD_FORM)),
            (Some("multipart/form-data"), Err(READ_FAILED)),
        ];
        for (raw, expected) in cases {
            let got = boundary(raw).map_err(|f| f.message);
            assert_eq!(got, expected.map(str::to_owned), "{raw:?}");
        }
    }

    #[test]
    fn audio_mime_accepts_webm_opus_mp4_and_wav_only() {
        let cases = [
            ("audio/webm", Some("audio/webm")),
            ("audio/webm; codecs=opus", Some("audio/webm")),
            ("audio/webm; codecs=\"opus\"", Some("audio/webm")),
            ("audio/webm; codecs=vp9", None),
            ("audio/mp4", Some("audio/mp4")),
            ("audio/ogg", Some("audio/ogg")),
            ("audio/opus", Some("audio/ogg")),
            ("audio/x-wav", Some("audio/wav")),
            ("image/png", None),
            ("", None),
        ];
        for (raw, expected) in cases {
            assert_eq!(normalize_audio_mime(raw), expected, "{raw:?}");
        }
    }

    #[test]
    fn parse_audio_accepts_one_named_audio_file() {
        let body = multipart("B", "audio", Some("voice.webm"), "audio/webm", b"\x1a\x45");
        let audio = parse_audio("B", &body).unwrap();
        assert_eq!(audio, Audio { bytes: b"\x1a\x45".to_vec(), mime: "audio/webm" });
        assert_eq!(audio.file_name(), "recording.webm");
    }

    #[test]
    fn parse_audio_rejects_bad_requests_with_the_old_messages() {
        let cases: Vec<(Vec<u8>, u16, &str)> = vec![
            (b"garbage".to_vec(), 400, READ_FAILED),
            (multipart("B", "other", Some("v.webm"), "audio/webm", b"x"), 400, ONE_FIELD),
            (multipart("B", "audio", None, "audio/webm", b"x"), 400, ONE_FIELD),
            (multipart("B", "audio", Some("v.webm"), "audio/webm", b""), 400, "Аудиозапись пуста."),
            (multipart("B", "audio", Some("v.txt"), "text/plain", b"x"), 415, "Поддерживаются записи WebM/Opus, OGG/Opus, MP4/AAC и WAV."),
        ];
        for (body, status, message) in cases {
            let failure = parse_audio("B", &body).unwrap_err();
            assert_eq!((failure.status, failure.message), (status, message));
        }
    }

    #[test]
    fn parse_audio_rejects_oversized_audio() {
        let data = vec![1u8; MAX_AUDIO_BYTES + 1];
        let body = multipart("B", "audio", Some("v.wav"), "audio/wav", &data);
        let failure = parse_audio("B", &body).unwrap_err();
        assert_eq!(failure.status, 413);
    }

    #[test]
    fn token_is_one_clean_line() {
        let cases = [
            (&b"secret\n"[..], Some("secret")),
            (&b"  tok  "[..], Some("tok")),
            (&b""[..], None),
            (&b"a\nb"[..], None),
            (&b"a\0b"[..], None),
        ];
        for (output, expected) in cases {
            assert_eq!(parse_token(output).as_deref(), expected, "{output:?}");
        }
    }

    #[test]
    fn whisper_answers_map_to_text_or_the_old_errors() {
        let cases: Vec<(u16, &[u8], Result<String, (u16, &str)>)> = vec![
            (200, "{\"text\":\"  привет  \"}".as_bytes(), Ok("привет".to_owned())),
            (200, br#"{"text":"   "}"#, Err((422, "В записи не удалось распознать речь."))),
            (200, b"<html>", Err((502, "Сервис распознавания вернул некорректный ответ."))),
            (429, b"{}", Err((503, "Сервис распознавания временно занят."))),
            (503, b"{}", Err((503, "Сервис распознавания временно занят."))),
            (401, b"{}", Err((502, "Сервис распознавания не смог обработать запись."))),
        ];
        for (status, body, expected) in cases {
            let got = read_whisper(status, body).map_err(|f| (f.status, f.message));
            assert_eq!(got, expected, "{status}");
        }
    }

    #[test]
    fn whisper_form_carries_model_format_and_the_audio() {
        let audio = Audio { bytes: b"AUD".to_vec(), mime: "audio/wav" };
        let form = String::from_utf8_lossy(&whisper_form("X", &audio)).into_owned();
        assert!(form.contains("name=\"model\"\r\n\r\nwhisper-1"));
        assert!(form.contains("name=\"response_format\"\r\n\r\njson"));
        assert!(form.contains("filename=\"recording.wav\"\r\nContent-Type: audio/wav\r\n\r\nAUD\r\n--X--"));
    }
}
