//! Read the next release's workflow index during automatic rollback.
use super::{
    helpers::{hex_digest, invalid_store},
    types::{JobRecord, JobState, Store},
};
use serde::Deserialize;
use std::{fs, io, path::Path, sync::Arc};

#[derive(Deserialize)]
pub(super) struct Index {
    jobs: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    request_key: String,
    state: JobState,
    digest: String,
}

pub(super) fn workflow(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().ends_with(b".workflow-jobs.json"))
}

impl Entry {
    fn read(&self, path: &Path) -> io::Result<JobRecord> {
        let digest = &self.digest;
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid_store("invalid workflow record name"));
        }
        let bytes = fs::read(path.with_extension(format!("run-{digest}")))?;
        if hex_digest(&bytes) != *digest {
            return Err(invalid_store("workflow record checksum mismatch"));
        }
        let job: JobRecord = serde_json::from_slice(&bytes).map_err(invalid_store)?;
        if job.id != self.id || job.request_key != self.request_key || job.state != self.state {
            return Err(invalid_store("workflow record does not match index"));
        }
        Ok(job)
    }
}

impl Index {
    pub fn load(self, path: &Path) -> io::Result<Store> {
        let mut jobs = Vec::with_capacity(self.jobs.len());
        for entry in self.jobs {
            match entry.read(path) {
                Ok(job) => jobs.push(Arc::new(job)),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::InvalidData | io::ErrorKind::NotFound
                    ) =>
                {
                    crate::application::log_queue::line(format!(
                        "skipping workflow {}: {error}",
                        entry.id
                    ));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(Store { jobs })
    }
}
