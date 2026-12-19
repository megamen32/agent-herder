//! Edge of the attachment store: private files in the directory the old
//! TypeScript store used (`<id>.json` metadata, `<id>.<ext>` blob). Decisions
//! live in `upload`; this file only moves bytes.
use super::upload::{self, Upload};
use serde_json::Value;
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, ErrorKind, Write},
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
        let mode = fs::metadata(dir.join(first.blob_name())).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let dir_mode = fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(dir_mode & 0o777, 0o700);
    }
}
