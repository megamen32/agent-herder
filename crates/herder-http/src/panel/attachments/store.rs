//! Edge of the attachment store: private files in the directory the old
//! TypeScript store used (`<id>.json` metadata, `<id>.<ext>` blob). Decisions
//! live in `upload`; this file only moves bytes.
use super::{
    owner::{self, Capabilities, DeliveryError, DeliveryLimits, Scope},
    upload::{self, Kind, Upload},
};
use herder::domain::attachment::{InlineAttachment, MAX_ATTACHMENT_BYTES, validate_attachments};
use serde_json::Value;
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const LOCK_FILE: &str = "store.lock";

#[derive(Debug)]
pub enum SaveError {
    Full,
    Io,
}

pub fn directory() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".local/state/agent-herder/session-images"))
}

/// Writes the upload unless the same content address is already stored, and
/// returns the composer view. The directory lock serializes writers.
pub fn save(dir: &Path, upload: &Upload) -> Result<Value, SaveError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|_| SaveError::Io)?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .mode(0o600)
        .open(dir.join(LOCK_FILE))
        .map_err(|_| SaveError::Io)?;
    lock.lock().map_err(|_| SaveError::Io)?;

    let record_path = dir.join(format!("{}.json", upload.id));
    match fs::read(&record_path) {
        Ok(text) => {
            let record: Value = serde_json::from_slice(&text).map_err(|_| SaveError::Io)?;
            if let Some(scope) = &upload.scope {
                let (kind, file, _) = load_bound(
                    dir,
                    &upload.id,
                    scope,
                    MAX_ATTACHMENT_BYTES,
                    Capabilities {
                        image: true,
                        file: true,
                    },
                )
                .map_err(|_| SaveError::Io)?;
                if kind != upload.kind
                    || file
                        != upload::inline(&upload.file_name, &upload.mime_type, &upload.bytes)
                            .map_err(|_| SaveError::Io)?
                {
                    return Err(SaveError::Io);
                }
            }
            return Ok(upload::public_view(&record));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(_) => return Err(SaveError::Io),
    }

    let (entries, used) = scan(dir).map_err(|_| SaveError::Io)?;
    if !upload::has_room(entries, used, upload.bytes.len()) {
        return Err(SaveError::Full);
    }
    let blob_path = dir.join(upload.blob_name());
    write_new(&blob_path, &upload.bytes)?;
    let record = upload::record(upload, &blob_path.to_string_lossy());
    write_new(&record_path, record.to_string().as_bytes())?;
    Ok(upload::public_view(&record))
}

/// The stored bytes and content type for a content address, if present.
pub fn content(dir: &Path, id: &str) -> Option<(Vec<u8>, String)> {
    if !upload::is_sha256_hex(id) {
        return None;
    }
    let record: Value =
        serde_json::from_slice(&fs::read(dir.join(format!("{id}.json"))).ok()?).ok()?;
    // Only the file name of the recorded path is used: the blob stays in `dir`.
    let blob = Path::new(record["path"].as_str()?).file_name()?;
    let bytes = fs::read(dir.join(blob)).ok()?;
    Some((bytes, record["mimeType"].as_str()?.to_owned()))
}

const MAX_RECORD_BYTES: usize = 64 * 1024;

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, DeliveryError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| DeliveryError::Reattach)?;
    if !metadata.is_file() {
        return Err(DeliveryError::Reattach);
    }
    if metadata.len() > limit as u64 {
        return Err(DeliveryError::TooLarge);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|_| DeliveryError::Reattach)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| DeliveryError::Reattach)?;
    if bytes.len() > limit {
        return Err(DeliveryError::TooLarge);
    }
    Ok(bytes)
}
/// Validate the immutable V2 record before reading bytes. Old records have no
/// verified target and cannot be used for delivery, even if their preview works.
fn load_bound(
    dir: &Path,
    id: &str,
    scope: &Scope,
    remaining: usize,
    caps: Capabilities,
) -> Result<(Kind, InlineAttachment, usize), DeliveryError> {
    if !upload::is_sha256_hex(id) {
        return Err(DeliveryError::Reattach);
    }
    let record: Value = serde_json::from_slice(&read_bounded(
        &dir.join(format!("{id}.json")),
        MAX_RECORD_BYTES,
    )?)
    .map_err(|_| DeliveryError::Reattach)?;
    let bound = owner::bound_record(id, &record, scope, remaining, caps)?;
    // Never follow a path supplied by metadata; the content address determines it.
    let bytes = read_bounded(&dir.join(format!("{id}.{}", bound.extension)), bound.size)?;
    let file = owner::verify_blob(&bound, id, scope, &bytes)?;
    Ok((bound.kind, file, bound.size))
}
pub(super) fn delivery(
    dir: &Path,
    ids: &[String],
    scope: &Scope,
    caps: impl Into<DeliveryLimits>,
) -> Result<Vec<InlineAttachment>, DeliveryError> {
    let limits = caps.into();
    if ids.len() > limits.max_files { return Err(DeliveryError::TooLarge); }
    let mut remaining = limits.max_bytes;
    let mut files = Vec::with_capacity(ids.len());
    for id in ids {
        let (_, file, size) = load_bound(dir, id, scope, remaining, limits.kinds)?;
        remaining -= size;
        files.push(file);
    }
    validate_attachments(&files).map_err(|_| DeliveryError::TooLarge)?;
    Ok(files)
}

fn scan(dir: &Path) -> io::Result<(usize, u64)> {
    let mut entries = 0;
    let mut used = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        entries += 1;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_file() && upload::is_blob_name(&name) {
            used += entry.metadata()?.len();
        }
    }
    Ok((entries, used))
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), SaveError> {
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path);
    match created {
        Ok(mut file) => file.write_all(bytes).map_err(|_| SaveError::Io),
        // A blob left by an interrupted earlier write is reused when identical.
        Err(error)
            if error.kind() == ErrorKind::AlreadyExists
                && fs::read(path).ok().as_deref() == Some(bytes) =>
        {
            Ok(())
        }
        Err(_) => Err(SaveError::Io),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn text_upload() -> Upload {
        let request = upload::UploadRequest {
            harness: "codex".into(),
            session_id: "s1".into(),
            file_name: "a.txt".into(),
            mime_type: "text/plain".into(),
            data_base64: "aGVsbG8=".into(),
        };
        upload::prepare(upload::Kind::File, request).unwrap()
    }

    #[test]
    fn bound_delivery_rejects_legacy_foreign_and_aggregate_excess_without_using_recorded_paths() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let scope = Scope {
            host: "h".into(),
            harness: "codex".into(),
            session: "s1".into(),
            instance: "i".into(),
            session_ref: "r".into(),
        };
        let cap = Capabilities {
            image: false,
            file: true,
        };
        let old = text_upload();
        save(dir, &old).unwrap();
        assert_eq!(
            delivery(dir, &[old.id], &scope, cap),
            Err(DeliveryError::Reattach)
        );
        let request = |name: &str, data: String| upload::UploadRequest {
            harness: "codex".into(),
            session_id: "s1".into(),
            file_name: name.into(),
            mime_type: "text/plain".into(),
            data_base64: data,
        };
        let first = upload::prepare_bound(
            Kind::File,
            request("fixture.txt", "aGVsbG8=".into()),
            scope.clone(),
        )
        .unwrap();
        let mut foreign = scope.clone();
        foreign.host = "another-host".into();
        let other = upload::prepare_bound(
            Kind::File,
            request("fixture.txt", "aGVsbG8=".into()),
            foreign.clone(),
        )
        .unwrap();
        assert_ne!(first.id, other.id);
        save(dir, &first).unwrap();
        assert_eq!(save(dir, &first).unwrap()["id"], first.id);
        assert_eq!(
            delivery(dir, &[first.id.clone()], &foreign, cap),
            Err(DeliveryError::Reattach)
        );
        assert_eq!(
            delivery(dir, &[first.id.clone()], &scope, cap).unwrap()[0].data_base64,
            "aGVsbG8="
        );
        use base64::Engine;
        let big = upload::prepare_bound(
            Kind::File,
            request(
                "big.txt",
                base64::engine::general_purpose::STANDARD.encode(vec![b'a'; MAX_ATTACHMENT_BYTES]),
            ),
            scope.clone(),
        )
        .unwrap();
        save(dir, &big).unwrap();
        assert_eq!(
            delivery(dir, &[big.id, first.id.clone()], &scope, cap),
            Err(DeliveryError::TooLarge)
        );
        fs::write(dir.join(first.blob_name()), b"other").unwrap();
        assert_eq!(
            delivery(dir, &[first.id], &scope, cap),
            Err(DeliveryError::Reattach)
        );
    }

    #[test]
    fn save_then_content_round_trips_with_private_modes() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("session-images");
        let first = text_upload();
        let view = save(&dir, &first).ok().unwrap();
        assert_eq!(view["url"], format!("/api/session-files/{}", first.id));
        // The same content is answered from the existing record.
        let again = save(&dir, &text_upload()).ok().unwrap();
        assert_eq!(again, view);
        let (bytes, mime) = content(&dir, &first.id).unwrap();
        assert_eq!(bytes, b"hello");
        assert_eq!(mime, "text/plain");
        assert!(content(&dir, &"0".repeat(64)).is_none());
        let mode = fs::metadata(dir.join(first.blob_name()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let dir_mode = fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(dir_mode & 0o777, 0o700);
    }
}
