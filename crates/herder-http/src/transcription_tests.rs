use super::*;

fn multipart(
    boundary: &str,
    name: &str,
    filename: Option<&str>,
    content_type: &str,
    data: &[u8],
) -> Vec<u8> {
    let file = filename
        .map(|f| format!("; filename=\"{f}\""))
        .unwrap_or_default();
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"{file}\r\nContent-Type: {content_type}\r\n\r\n"
    ).into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

#[test]
fn config_defaults_model_and_allows_an_unkeyed_server() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("transcription.json"),
        r#"{"endpoint":" https://example.test/v1/audio/transcriptions "}"#,
    )
    .unwrap();
    assert_eq!(
        load_config(dir.path()).unwrap(),
        Some(Config {
            endpoint: "https://example.test/v1/audio/transcriptions".into(),
            model: "whisper-1".into(),
            key: None,
        })
    );
}

#[test]
fn missing_config_is_not_configured() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_config(dir.path()).unwrap(), None);
}

#[test]
fn boundary_and_audio_parser_reject_bad_forms() {
    assert_eq!(
        boundary(Some("multipart/form-data; boundary=\"B\"")).unwrap(),
        "B"
    );
    assert_eq!(
        boundary(Some("application/json")).unwrap_err().message,
        BAD_FORM
    );
    let audio = parse_audio(
        "B",
        &multipart("B", "audio", Some("v.ogg"), "audio/ogg", b"opus"),
    )
    .unwrap();
    assert_eq!(
        audio,
        Audio {
            bytes: b"opus".to_vec(),
            mime: "audio/ogg"
        }
    );
    assert_eq!(audio.file_name(), "recording.ogg");
    assert_eq!(parse_audio("B", b"bad").unwrap_err().message, READ_FAILED);
    assert_eq!(
        parse_audio(
            "B",
            &multipart("B", "other", Some("v.ogg"), "audio/ogg", b"x")
        )
        .unwrap_err()
        .message,
        ONE_FIELD
    );
}

#[test]
fn audio_mime_accepts_supported_types_only() {
    for (raw, expected) in [
        ("audio/webm; codecs=opus", Some("audio/webm")),
        ("audio/mp4", Some("audio/mp4")),
        ("audio/ogg", Some("audio/ogg")),
        ("audio/opus", Some("audio/ogg")),
        ("audio/x-wav", Some("audio/wav")),
        ("audio/webm; codecs=vp9", None),
        ("image/png", None),
    ] {
        assert_eq!(normalize_audio_mime(raw), expected, "{raw}");
    }
}

#[test]
fn upstream_response_becomes_text_or_a_plain_failure() {
    assert_eq!(
        read_whisper(200, "{\"text\":\"  привет  \"}".as_bytes()).unwrap(),
        "привет"
    );
    assert_eq!(
        read_whisper(200, br#"{"text":" "}"#).unwrap_err().status,
        422
    );
    assert_eq!(read_whisper(503, b"{}").unwrap_err().status, 503);
    assert_eq!(read_whisper(401, b"{}").unwrap_err().status, 502);
}

#[test]
fn multipart_contains_configured_model_and_exact_audio_bytes() {
    let audio = Audio {
        bytes: b"AUD".to_vec(),
        mime: "audio/wav",
    };
    let config = Config {
        endpoint: "https://example.test".into(),
        model: "custom".into(),
        key: Some("secret".into()),
    };
    let form = String::from_utf8_lossy(&whisper_form("X", &config, &audio)).into_owned();
    assert!(form.contains("name=\"model\"\r\n\r\ncustom"));
    assert!(form.contains("name=\"response_format\"\r\n\r\njson"));
    assert!(
        form.contains("filename=\"recording.wav\"\r\nContent-Type: audio/wav\r\n\r\nAUD\r\n--X--")
    );
}

#[test]
fn key_file_must_be_private() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("key");
    fs::write(&key, "secret").unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(
        dir.path().join("transcription.json"),
        serde_json::json!({"endpoint":"https://example.test","key_file":key}).to_string(),
    )
    .unwrap();
    assert_eq!(load_config(dir.path()).unwrap_err().message, KEY_INVALID);
}

#[test]
fn retry_policy_stays_inside_the_remaining_window() {
    assert_eq!(
        retry_delay(0, Duration::from_secs(1)),
        Some(Duration::from_millis(100))
    );
    assert_eq!(
        retry_delay(1, Duration::from_millis(50)),
        Some(Duration::from_millis(50))
    );
    assert_eq!(retry_delay(0, Duration::ZERO), None);
}
