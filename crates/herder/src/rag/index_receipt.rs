//! Durable source attempt marker. Partial/unknown writes are never replayed by
//! this CLI. A completed source cannot be replaced without a separate reconciler.
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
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

pub(super) struct Attempt {
    file: File,
}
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
            json!({"state":"pending","source_fingerprint":fingerprint,"points":count})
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
        writeln!(self.file, "{}", json!({"state":"completed","points":count}))
            .map_err(|_| "RAG receipt unavailable")?;
        self.file.sync_all().map_err(|_| "RAG receipt unavailable")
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
}
