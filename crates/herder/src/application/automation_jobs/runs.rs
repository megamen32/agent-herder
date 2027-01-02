//! The atomic rename publishes a small rollout-readable index. Until then the
//! previous index still names complete, immutable records, including on migration.
use super::{
    helpers::{hex_digest, invalid_store},
    types::{JobRecord, JobState, Store},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Write},
    path::Path,
    sync::Arc,
};

mod retirement;
pub(super) use retirement::Pending;

#[derive(Default, Serialize, Deserialize)]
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
    pub fn load(&mut self, path: &Path, old: Option<(&Index, &Store)>) -> io::Result<Store> {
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
        let mut valid = Vec::with_capacity(self.jobs.len());
        for entry in self.jobs.drain(..) {
            if let Some(job) = cached.get(&entry.digest) {
                jobs.push(Arc::clone(job));
            } else {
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
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            valid.push(entry);
        }
        self.jobs = valid;
        Ok(Store { jobs })
    }

    pub(super) fn changed_ids(&self, before: Option<&Self>) -> Vec<String> {
        let digests: HashMap<_, _> = before.into_iter().flat_map(|index| &index.jobs)
            .map(|job| (&job.id, &job.digest)).collect();
        self.jobs.iter().filter(|job| digests.get(&job.id) != Some(&&job.digest))
            .map(|job| job.id.clone()).collect()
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
            // ext4 auto_da_alloc orders data before a replacement rename only.
            let target = path.with_extension(format!("run-{digest}"));
            drop(
                File::options()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(&target)?,
            );
            fs::rename(tmp, target)?;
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
}

#[cfg(test)]
mod changes {
    use super::*;

    #[test]
    fn only_a_new_or_changed_run_is_invalidated() {
        let entry = |id: &str, digest: &str| Entry {
            id: id.into(), request_key: id.into(), state: JobState::Running, digest: digest.into(),
        };
        let before = Index { jobs: vec![entry("a", "1"), entry("b", "2"), entry("old", "3")] };
        let after = Index { jobs: vec![entry("b", "2"), entry("a", "4"), entry("new", "5")] };
        assert_eq!(after.changed_ids(Some(&before)), ["a", "new"]);
        assert!(after.changed_ids(Some(&after)).is_empty());
        assert_eq!(after.changed_ids(None), ["b", "a", "new"]);
    }
}
