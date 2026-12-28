//! The live store as it was last parsed, kept while its file is the same.
//!
//! Every operation on a job looks at the whole store, most of them change
//! nothing, and one waiting workflow can weigh ten megabytes: parsing it again
//! each time cost the idle owner more than a core.
use super::{helpers::invalid_store, types::Store};
use serde_json::Value;
use std::{
    fs::{File, Metadata},
    io::{self, Read},
    path::Path,
    sync::Arc,
};

/// Which bytes a file holds. Writers replace the file, so its number changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    device: u64,
    inode: u64,
    length: u64,
    modified_ns: i128,
}

/// `None` where files have no such number: then nothing is kept.
fn stamp(metadata: &Metadata) -> Option<Stamp> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(Stamp {
            device: metadata.dev(),
            inode: metadata.ino(),
            length: metadata.len(),
            modified_ns: i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec()),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// A field that holds `null` is an absent one when it comes back from the file.
fn as_read(mut store: Store) -> Store {
    for job in &mut store.jobs {
        if job.result == Some(Value::Null) || job.metadata == Some(Value::Null) {
            let job = Arc::make_mut(job);
            job.result.take_if(|value| value.is_null());
            job.metadata.take_if(|value| value.is_null());
        }
    }
    store
}

struct Kept {
    stamp: Stamp,
    store: Store,
    /// Held open, so that no later file can get the number of this one.
    _file: File,
}

#[derive(Default)]
pub(super) struct StoreCache {
    kept: Option<Kept>,
    #[cfg(test)]
    pub(super) parses: usize,
}

impl StoreCache {
    /// The store in the file at `path`; the caller holds the store lock.
    pub(super) fn read(&mut self, path: &Path) -> io::Result<Store> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.kept = None;
                return Ok(Store::default());
            }
            Err(error) => return Err(error),
        };
        let now = stamp(&file.metadata()?);
        if let Some(kept) = self.kept.as_ref().filter(|kept| Some(kept.stamp) == now) {
            return Ok(kept.store.clone());
        }
        self.kept = None;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        #[cfg(test)]
        {
            self.parses += 1;
        }
        let store: Store = serde_json::from_slice(&bytes).map_err(invalid_store)?;
        self.keep(file, &store);
        Ok(store)
    }

    /// `file` is the visible one and holds exactly `store`.
    pub(super) fn keep(&mut self, file: File, store: &Store) {
        self.kept = file.metadata().ok().as_ref().and_then(stamp)
            .map(|stamp| Kept { stamp, store: as_read(store.clone()), _file: file });
    }
}
