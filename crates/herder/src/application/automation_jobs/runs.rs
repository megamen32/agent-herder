//! The atomic rename publishes a small rollout-readable index. Until then the
//! previous index still names complete, immutable records, including on migration.
use super::{
    helpers::{hex_digest, invalid_store},
    types::{JobState, Store},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Write},
    path::Path,
    sync::Arc,
};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Index {
    pub jobs: Vec<Entry>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Entry {
    id: String,
    request_key: String,
    state: JobState,
    digest: String,
}

pub(super) fn workflow(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().ends_with(b".workflow-jobs.json"))
}

impl Index {
    pub fn load(&self, path: &Path, old: Option<(&Index, &Store)>) -> io::Result<Store> {
        let cached: HashMap<_, _> = old
            .into_iter()
            .flat_map(|(index, store)| {
                index
                    .jobs
                    .iter()
                    .map(|entry| &entry.digest)
                    .zip(&store.jobs)
            })
            .collect();
        let mut jobs = Vec::with_capacity(self.jobs.len());
        for entry in &self.jobs {
            if let Some(job) = cached.get(&entry.digest) {
                jobs.push(Arc::clone(job));
                continue;
            }
            let digest = &entry.digest;
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(invalid_store("invalid workflow record name"));
            }
            let bytes = fs::read(path.with_extension(format!("run-{digest}")))?;
            if hex_digest(&bytes) != *digest {
                return Err(invalid_store("workflow record checksum mismatch"));
            }
            jobs.push(Arc::new(
                serde_json::from_slice(&bytes).map_err(invalid_store)?,
            ));
        }
        Ok(Store { jobs })
    }

    pub fn stage(
        path: &Path,
        store: &Store,
        old: Option<(&Index, &Store)>,
        files: &mut Vec<File>,
    ) -> io::Result<Self> {
        let cached: HashMap<_, _> = old
            .into_iter()
            .flat_map(|(index, store)| store.jobs.iter().map(Arc::as_ptr).zip(&index.jobs))
            .collect();
        let mut jobs = Vec::with_capacity(store.jobs.len());
        for job in &store.jobs {
            if let Some(entry) = cached.get(&Arc::as_ptr(job)) {
                jobs.push(Entry::clone(entry));
                continue;
            }
            let bytes = serde_json::to_vec(job).map_err(invalid_store)?;
            let digest = hex_digest(&bytes);
            let tmp = path.with_extension("run-tmp");
            let mut file = File::create(&tmp)?;
            file.write_all(&bytes)?;
            fs::rename(tmp, path.with_extension(format!("run-{digest}")))?;
            files.push(file);
            jobs.push(Entry {
                id: job.id.clone(),
                request_key: job.request_key.clone(),
                state: job.state.clone(),
                digest,
            });
        }
        Ok(Self { jobs })
    }

    pub fn retire(&self, path: &Path, next: &Index) {
        let current: std::collections::HashSet<_> =
            next.jobs.iter().map(|entry| &entry.digest).collect();
        for entry in &self.jobs {
            if !current.contains(&entry.digest) {
                let _ = fs::remove_file(path.with_extension(format!("run-{}", entry.digest)));
            }
        }
    }
}
