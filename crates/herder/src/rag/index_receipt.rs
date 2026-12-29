//! Durable source attempt marker. Partial/unknown writes are never replayed by
//! this CLI. A completed source cannot be replaced without a separate reconciler.
use serde_json::Value;
#[cfg(any(unix, test))]
use serde_json::json;
use std::path::Path;
#[cfg(unix)]
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
};

pub(super) fn write_status(status: u16) -> bool {
    matches!(status, 200 | 201)
}
pub(super) fn completed_response(status: u16, body: &Value) -> bool {
    write_status(status) && body["status"] == "ok" && body["result"]["status"] == "completed"
}
pub(super) fn count_response(status: u16, body: &Value, expected: usize) -> bool {
    status == 200
        && body["status"] == "ok"
        && body["result"]["count"].as_u64() == Some(expected as u64)
}

#[cfg(any(unix, test))]
fn pending_record(fingerprint: &str, count: usize) -> Value {
    json!({"state":"pending","source_fingerprint":fingerprint,"points":count})
}
#[cfg(any(unix, test))]
fn completed_record(count: usize) -> Value {
    json!({"state":"completed","points":count})
}

#[cfg(unix)]
pub(super) struct Attempt {
    file: File,
}
#[cfg(unix)]
impl Attempt {
    pub(super) fn require_unattempted(dir: &Path, source: &str) -> Result<(), &'static str> {
        match fs::symlink_metadata(dir) {
            Ok(m)
                if m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0 =>
            {
                ()
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            _ => return Err("RAG receipt unavailable"),
        }
        match fs::symlink_metadata(dir.join(format!("{source}.jsonl"))) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            _ => Err("RAG source attempt exists; reconciliation required"),
        }
    }
    pub(super) fn begin(
        dir: &Path,
        source: &str,
        fingerprint: &str,
        count: usize,
    ) -> Result<Self, &'static str> {
        // Directory belongs next to the protected owner profile, independent of manifest name.
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(_) => return Err("RAG receipt unavailable"),
        }
        let m = fs::symlink_metadata(dir).map_err(|_| "RAG receipt unavailable")?;
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return Err("RAG receipt unavailable");
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dir.join(format!("{source}.jsonl")))
            .map_err(|_| "RAG source attempt exists; reconciliation required")?;
        writeln!(
            file,
            "{}",
            pending_record(fingerprint, count)
        )
        .map_err(|_| "RAG receipt unavailable")?;
        file.sync_all().map_err(|_| "RAG receipt unavailable")?;
        File::open(dir)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| "RAG receipt unavailable")?;
        File::open(dir.parent().ok_or("RAG receipt unavailable")?)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| "RAG receipt unavailable")?;
        Ok(Self { file })
    }
    pub(super) fn complete(mut self, count: usize) -> Result<(), &'static str> {
        writeln!(self.file, "{}", completed_record(count))
            .map_err(|_| "RAG receipt unavailable")?;
        self.file.sync_all().map_err(|_| "RAG receipt unavailable")
    }
}
// The durable Unix proof cannot be replaced with an ordinary Windows file
// create: owner DACL, no-reparse/same FileId and directory-entry durability
// must be established together. No value is constructible without that proof.
#[cfg(not(unix))]
pub(super) enum Attempt {}
#[cfg(not(unix))]
impl Attempt {
    const UNSUPPORTED: &'static str = "RAG receipt unsupported platform";
    pub(super) fn require_unattempted(_dir: &Path, _source: &str) -> Result<(), &'static str> {
        Err(Self::UNSUPPORTED)
    }
    pub(super) fn begin(
        _dir: &Path, _source: &str, _fingerprint: &str, _count: usize,
    ) -> Result<Self, &'static str> {
        Err(Self::UNSUPPORTED)
    }
    pub(super) fn complete(self, _count: usize) -> Result<(), &'static str> {
        match self {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_completed_receipt_is_accepted() {
        for invalid in [
            json!({}),
            json!({"result":{"status":"acknowledged"}}),
            json!({"result":{"status":"completed"}}),
            json!({"status":"error","result":{"status":"completed"}}),
            json!({"status":null,"result":{"status":"completed"}}),
        ] {
            assert!(!completed_response(200, &invalid));
        }
        assert!(completed_response(
            200,
            &json!({"status":"ok","result":{"status":"completed"}})
        ));
    }
    #[test]
    fn partial_or_implicit_http_receipts_are_rejected() {
        let completed = json!({"status":"ok","result":{"status":"completed"}});
        let count = json!({"status":"ok","result":{"count":3}});
        for status in [202, 206] {
            assert!(!completed_response(status, &completed));
            assert!(!count_response(status, &count, 3));
        }
        assert!(completed_response(201, &completed));
        assert!(count_response(200, &count, 3));
        assert!(!count_response(200, &json!({"result":{"count":3}}), 3));
        assert!(!count_response(200, &count, 2));
    }
    #[cfg(unix)]
    #[test]
    fn unknown_and_completed_attempts_block_replay_and_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("receipts");
        drop(Attempt::begin(&dir, "one", "fingerprint-a", 2).unwrap());
        assert!(Attempt::begin(&dir, "one", "fingerprint-a", 2).is_err());
        assert!(Attempt::begin(&dir, "one", "changed", 1).is_err());
        Attempt::begin(&dir, "two", "fingerprint-b", 1)
            .unwrap()
            .complete(1)
            .unwrap();
        assert!(Attempt::begin(&dir, "two", "fingerprint-b", 1).is_err());
    }
    #[test]
    fn portable_receipt_records_preserve_exact_attempt_contract() {
        assert_eq!(pending_record("fixture", 2),
            json!({"state":"pending","source_fingerprint":"fixture","points":2}));
        assert_eq!(completed_record(2), json!({"state":"completed","points":2}));
    }

    #[cfg(not(unix))]
    #[test]
    fn unsupported_receipt_does_not_create_or_replace_an_attempt() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("receipts");
        assert_eq!(Attempt::require_unattempted(&dir, "one"), Err(Attempt::UNSUPPORTED));
        assert!(matches!(Attempt::begin(&dir, "one", "fixture", 2), Err(Attempt::UNSUPPORTED)));
        assert!(!dir.exists());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("one.jsonl");
        std::fs::write(&path, b"fixture pending").unwrap();
        assert!(matches!(Attempt::begin(&dir, "one", "fixture", 2), Err(Attempt::UNSUPPORTED)));
        assert_eq!(std::fs::read(&path).unwrap(), b"fixture pending");
    }
}
