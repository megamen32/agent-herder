//! Durable source attempt marker. Partial/unknown writes are never replayed by
//! this CLI. A completed source cannot be replaced without a separate reconciler.
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(super) fn completed_response(body: &Value) -> bool {
    body["result"]["status"] == "completed"
        && body.get("status").is_none_or(|status| status == "ok")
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
            json!({"status":"error","result":{"status":"completed"}}),
            json!({"status":null,"result":{"status":"completed"}}),
        ] {
            assert!(!completed_response(&invalid));
        }
        assert!(completed_response(
            &json!({"status":"ok","result":{"status":"completed"}})
        ));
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
