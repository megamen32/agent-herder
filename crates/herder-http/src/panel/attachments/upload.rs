//! Pure rules for composer attachments: the request body, file checks, content
//! addressing and store capacity. Nothing here touches the disk or the clock.
use super::owner::Scope;
use base64::{
    Engine,
    alphabet::STANDARD,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use herder::domain::attachment::{InlineAttachment, MAX_ATTACHMENT_BYTES};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MIB: usize = 1024 * 1024;
pub const MAX_STORE_BYTES: u64 = 256 * MIB as u64;
pub const MAX_STORE_ENTRIES: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image,
    File,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::File => "file",
        }
    }

    pub fn route(self) -> &'static str {
        match self {
            Self::Image => "/api/session-images",
            Self::File => "/api/session-files",
        }
    }

    pub fn max_bytes(self) -> usize {
        match self {
            Self::Image => 5 * MIB,
            Self::File => 16 * MIB,
        }
    }

    /// Inline transport budget plus bounded JSON metadata.
    pub fn body_limit(self) -> usize {
        MAX_ATTACHMENT_BYTES.div_ceil(3) * 4 + 64 * 1024
    }

    pub fn invalid_body(self) -> &'static str {
        match self {
            Self::Image => "Некорректное изображение.",
            Self::File => "Некорректный файл.",
        }
    }

    pub fn bad_format(self) -> &'static str {
        match self {
            Self::Image => "Прикрепите изображение PNG, JPEG или WebP.",
            Self::File => "Некорректный файл.",
        }
    }

    pub fn too_large(self) -> &'static str {
        match self {
            Self::Image => "Изображение должно быть не больше 5 МБ.",
            Self::File => "Файл должен быть не больше 16 МБ.",
        }
    }
}

/// The five fields the composer sends, as received.
#[derive(Debug, PartialEq, Eq)]
pub struct UploadRequest {
    pub harness: String,
    pub session_id: String,
    pub file_name: String,
    pub mime_type: String,
    pub data_base64: String,
}

/// A validated upload, ready to be written. `bytes` is the decoded content.
#[derive(Debug, PartialEq, Eq)]
pub struct Upload {
    pub(super) scope: Option<Scope>,
    pub kind: Kind,
    pub harness: String,
    pub session_id: String,
    pub id: String,
    pub file_name: String,
    pub mime_type: String,
    pub extension: String,
    pub bytes: Vec<u8>,
}

impl Upload {
    pub fn blob_name(&self) -> String {
        format!("{}.{}", self.id, self.extension)
    }
}

pub fn parse_request(body: &[u8], kind: Kind) -> Result<UploadRequest, &'static str> {
    let value: Value = serde_json::from_slice(body).map_err(|_| kind.invalid_body())?;
    let field = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or(kind.invalid_body())
    };
    Ok(UploadRequest {
        harness: field("harness")?,
        session_id: field("sessionId")?,
        file_name: field("fileName")?,
        mime_type: field("mimeType")?,
        data_base64: field("dataBase64")?,
    })
}

/// Same shape the old server accepted: standard alphabet, `=` only at the end.
pub fn is_base64_text(text: &str) -> bool {
    let body = text.trim_end_matches('=');
    text.len() - body.len() <= 2
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let engine = GeneralPurpose::new(
        &STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    if is_base64_text(text) {
        engine.decode(text).ok()
    } else {
        None
    }
}

fn image_extension(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

/// The lowercase extension of `name` when it is 1 to 12 ASCII alphanumerics.
pub fn file_extension(name: &str) -> Option<String> {
    let (_, ext) = name.rsplit_once('.')?;
    (!ext.is_empty() && ext.len() <= 12 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| ext.to_ascii_lowercase())
}

pub(super) fn extension_for(kind: Kind, mime: &str, name: &str) -> Option<String> {
    match kind {
        Kind::Image => image_extension(mime).map(str::to_owned),
        Kind::File => Some(file_extension(name).unwrap_or_else(|| "bin".to_owned())),
    }
}

/// Magic bytes must match the declared image type; other files pass as files.
pub fn content_matches(kind: Kind, mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "image/png" => bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]),
        "image/jpeg" => bytes.starts_with(&[255, 216, 255]),
        "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        _ => kind == Kind::File,
    }
}

/// Path separators and control characters become `_`; an empty name falls back.
pub fn safe_file_name(raw: &str, extension: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c == '\\' || c == '/' || (c as u32) <= 0x1f {
                '_'
            } else {
                c
            }
        })
        .take(200)
        .collect();
    if cleaned.is_empty() {
        format!("image.{extension}")
    } else {
        cleaned
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The content address: the same bytes in another chat or name get another id.
pub fn content_id(harness: &str, session_id: &str, file_name: &str, bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(harness.as_bytes());
    hasher.update([0]);
    hasher.update(session_id.as_bytes());
    hasher.update([0]);
    hasher.update(file_name.as_bytes());
    hasher.update([0]);
    hasher.update(bytes);
    hex(&hasher.finalize())
}

pub fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_printable_ascii(text: &str) -> bool {
    text.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

/// Every check of the upload, in the old order. The first failure wins.
pub fn prepare(kind: Kind, request: UploadRequest) -> Result<Upload, &'static str> {
    let extension =
        extension_for(kind, &request.mime_type, &request.file_name).ok_or(kind.bad_format())?;
    if request.mime_type.is_empty() || !is_printable_ascii(&request.mime_type) {
        return Err(kind.bad_format());
    }
    let bytes = decode(&request.data_base64).ok_or(kind.bad_format())?;
    if bytes.is_empty() || bytes.len() > kind.max_bytes() {
        return Err(kind.too_large());
    }
    if !content_matches(kind, &request.mime_type, &bytes) {
        return Err("Содержимое файла не соответствует формату изображения.");
    }
    let file_name = safe_file_name(&request.file_name, &extension);
    let id = content_id(&request.harness, &request.session_id, &file_name, &bytes);
    Ok(Upload {
        scope: None,
        kind,
        harness: request.harness,
        session_id: request.session_id,
        id,
        file_name,
        mime_type: request.mime_type,
        extension,
        bytes,
    })
}

/// V2 IDs include the full verified owner, MIME and kind; JSON encodes tuple
/// boundaries unambiguously. The old ID algorithm remains only for old records.
pub(super) fn bound_id(scope: &Scope, kind: Kind, name: &str, mime: &str, bytes: &[u8]) -> String {
    let metadata = serde_json::to_vec(&("attachment-v2", scope, kind.name(), name, mime))
        .expect("serializable binding");
    let mut digest = Sha256::new();
    digest.update(metadata);
    digest.update([0]);
    digest.update(bytes);
    hex(&digest.finalize())
}
pub(super) fn inline(
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<InlineAttachment, &'static str> {
    let result = InlineAttachment {
        name: name.into(),
        mime_type: mime.into(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
    };
    result.validate()?;
    Ok(result)
}
pub(super) fn prepare_bound(
    kind: Kind,
    request: UploadRequest,
    scope: Scope,
) -> Result<Upload, &'static str> {
    let mut upload = prepare(kind, request)?;
    if upload.bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err("Вложения: до 2 МБ суммарно.");
    }
    inline(&upload.file_name, &upload.mime_type, &upload.bytes)?;
    upload.id = bound_id(
        &scope,
        kind,
        &upload.file_name,
        &upload.mime_type,
        &upload.bytes,
    );
    upload.scope = Some(scope);
    Ok(upload)
}

/// The metadata record stored beside the blob; field names match the old store.
pub fn record(upload: &Upload, blob_path: &str) -> Value {
    let mut value = json!({
        "id": upload.id,
        "harness": upload.harness,
        "sessionId": upload.session_id,
        "fileName": upload.file_name,
        "mimeType": upload.mime_type,
        "bytes": upload.bytes.len(),
        "kind": upload.kind.name(),
        "url": format!("{}/{}", upload.kind.route(), upload.id),
        "path": blob_path,
    });
    if let Some(scope) = &upload.scope {
        value["bindingV2"] = json!(scope);
    }
    value
}

/// What the composer keeps after an upload: no harness, session or path.
pub fn public_view(record: &Value) -> Value {
    let pick = |key: &str| record.get(key).cloned().unwrap_or(Value::Null);
    json!({
        "id": pick("id"),
        "fileName": pick("fileName"),
        "mimeType": pick("mimeType"),
        "bytes": pick("bytes"),
        "kind": pick("kind"),
        "url": pick("url"),
    })
}

/// Entries of the store directory that hold blobs (metadata and lock excluded).
pub fn is_blob_name(name: &str) -> bool {
    name != "store.lock" && !name.ends_with(".json")
}

/// Room for one more blob: the directory entry count and the total size cap.
pub fn has_room(entries: usize, used: u64, incoming: usize) -> bool {
    entries <= MAX_STORE_ENTRIES && used + incoming as u64 <= MAX_STORE_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[137, 80, 78, 71, 13, 10, 26, 10, 0, 0];

    fn b64(bytes: &[u8]) -> String {
        GeneralPurpose::new(&STANDARD, GeneralPurposeConfig::new()).encode(bytes)
    }

    fn request(name: &str, mime: &str, data: &str) -> UploadRequest {
        UploadRequest {
            harness: "codex".into(),
            session_id: "s1".into(),
            file_name: name.into(),
            mime_type: mime.into(),
            data_base64: data.into(),
        }
    }

    #[test]
    fn parse_request_needs_all_five_string_fields() {
        let ok = br#"{"harness":"codex","sessionId":"s1","fileName":"a.png","mimeType":"image/png","dataBase64":"AA=="}"#;
        assert_eq!(parse_request(ok, Kind::Image).unwrap().session_id, "s1");
        let missing = br#"{"harness":"codex","sessionId":"s1","fileName":"a.png","mimeType":"image/png"}"#;
        assert_eq!(parse_request(missing, Kind::Image), Err("Некорректное изображение."));
        let wrong_type = br#"{"harness":1,"sessionId":"s1","fileName":"a","mimeType":"x","dataBase64":""}"#;
        assert_eq!(parse_request(wrong_type, Kind::File), Err("Некорректный файл."));
        assert_eq!(parse_request(b"not json", Kind::File), Err("Некорректный файл."));
    }

    #[test]
    fn base64_text_accepts_only_the_standard_alphabet_with_trailing_padding() {
        let cases = [("", true), ("AAAA", true), ("AA==", true), ("AA=A", false), ("A*AA", false), ("AAA===", false)];
        for (text, expected) in cases {
            assert_eq!(is_base64_text(text), expected, "{text:?}");
        }
    }

    #[test]
    fn file_extension_is_lowercase_alphanumeric_up_to_twelve_chars() {
        let cases = [
            ("report.PDF", Some("pdf")),
            ("archive.tar.gz", Some("gz")),
            ("noext", None),
            ("trailing.", None),
            ("with space.a b", None),
            ("x.abcdefghijklm", None),
        ];
        for (name, expected) in cases {
            assert_eq!(file_extension(name).as_deref(), expected, "{name:?}");
        }
    }

    #[test]
    fn magic_bytes_must_match_declared_image_type() {
        let webp = b"RIFF\0\0\0\0WEBPVP8 ";
        let cases = [
            (Kind::Image, "image/png", PNG, true),
            (Kind::Image, "image/png", b"GIF89a", false),
            (Kind::Image, "image/jpeg", &[255, 216, 255, 224], true),
            (Kind::Image, "image/webp", webp, true),
            (Kind::Image, "image/webp", b"RIFF\0\0\0\0WAVE", false),
            (Kind::File, "application/pdf", b"anything", true),
            (Kind::File, "image/png", b"not a png", false),
        ];
        for (kind, mime, bytes, expected) in cases {
            assert_eq!(content_matches(kind, mime, bytes), expected, "{mime} {bytes:?}");
        }
    }

    #[test]
    fn safe_file_name_replaces_separators_and_controls_and_falls_back() {
        assert_eq!(safe_file_name("a/b\\c\u{1}d.png", "png"), "a_b_c_d.png");
        assert_eq!(safe_file_name("", "jpg"), "image.jpg");
        assert_eq!(safe_file_name(&"x".repeat(300), "png").chars().count(), 200);
    }

    #[test]
    fn content_id_is_sha256_hex_and_depends_on_scope_and_name() {
        let id = content_id("codex", "s1", "a.txt", b"hi");
        assert!(is_sha256_hex(&id));
        assert_eq!(id, content_id("codex", "s1", "a.txt", b"hi"));
        assert_ne!(id, content_id("codex", "s2", "a.txt", b"hi"));
        assert_ne!(id, content_id("codex", "s1", "b.txt", b"hi"));
        assert_ne!(id, content_id("claude", "s1", "a.txt", b"hi"));
        assert_ne!(id, content_id("codex", "s1", "a.txt", b"ho"));
    }

    #[test]
    fn sha256_format_is_lowercase_hex_of_64_chars() {
        let cases = [
            (&"a".repeat(64) as &str, true),
            (&"A".repeat(64), false),
            (&"a".repeat(63), false),
            (&format!("{}g", "a".repeat(63)), false),
            ("../etc/passwd", false),
        ];
        for (text, expected) in cases {
            assert_eq!(is_sha256_hex(text), expected, "{text}");
        }
    }

    #[test]
    fn prepare_accepts_a_matching_image_and_names_the_blob() {
        let upload = prepare(Kind::Image, request("shot.PNG", "image/png", &b64(PNG))).unwrap();
        assert_eq!(upload.extension, "png");
        assert_eq!(upload.bytes, PNG);
        assert_eq!(upload.blob_name(), format!("{}.png", upload.id));
    }

    #[test]
    fn prepare_rejects_each_invalid_input_with_the_old_message() {
        let big_image = vec![0u8; 5 * MIB + 1];
        let mut png_big = PNG.to_vec();
        png_big.resize(5 * MIB + 1, 0);
        let cases: Vec<(Kind, UploadRequest, &str)> = vec![
            (Kind::Image, request("a.gif", "image/gif", &b64(PNG)), "Прикрепите изображение PNG, JPEG или WebP."),
            (Kind::Image, request("a.png", "image/png", "AA*A"), "Прикрепите изображение PNG, JPEG или WebP."),
            (Kind::File, request("a.txt", "text/plain", "AA*A"), "Некорректный файл."),
            (Kind::File, request("a.txt", "text/plain", ""), "Файл должен быть не больше 16 МБ."),
            (Kind::Image, request("a.png", "image/png", &b64(&png_big)), "Изображение должно быть не больше 5 МБ."),
            (Kind::Image, request("a.png", "image/png", &b64(&big_image)), "Изображение должно быть не больше 5 МБ."),
            (Kind::Image, request("a.png", "image/png", &b64(b"GIF89a")), "Содержимое файла не соответствует формату изображения."),
            (Kind::File, request("a.txt", "text/\nplain", &b64(b"x")), "Некорректный файл."),
        ];
        for (kind, req, expected) in cases {
            assert_eq!(prepare(kind, req).unwrap_err(), expected);
        }
    }

    #[test]
    fn prepare_gives_unnamed_files_the_bin_extension() {
        let upload = prepare(Kind::File, request("", "text/plain", &b64(b"hi"))).unwrap();
        assert_eq!(upload.extension, "bin");
        assert_eq!(upload.file_name, "image.bin");
    }

    #[test]
    fn capacity_stops_at_entry_count_and_total_size() {
        let cases = [
            (0, 0, 10, true),
            (MAX_STORE_ENTRIES, 0, 10, true),
            (MAX_STORE_ENTRIES + 1, 0, 10, false),
            (1, MAX_STORE_BYTES - 10, 10, true),
            (1, MAX_STORE_BYTES - 9, 10, false),
        ];
        for (entries, used, incoming, expected) in cases {
            assert_eq!(has_room(entries, used, incoming), expected, "{entries} {used} {incoming}");
        }
    }

    #[test]
    fn blob_names_exclude_metadata_and_lock() {
        assert!(is_blob_name("abc.png"));
        assert!(!is_blob_name("abc.json"));
        assert!(!is_blob_name("store.lock"));
    }

    #[test]
    fn public_view_keeps_only_the_composer_fields() {
        let upload = prepare(Kind::File, request("a.txt", "text/plain", &b64(b"hi"))).unwrap();
        let stored = record(&upload, "/state/x.txt");
        let view = public_view(&stored);
        assert_eq!(view["kind"], "file");
        assert_eq!(view["url"], format!("/api/session-files/{}", upload.id));
        assert!(view.get("path").is_none() && view.get("harness").is_none());
    }
}
