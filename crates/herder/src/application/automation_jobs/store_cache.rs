//! The live store as it was last parsed, kept while its file is the same.
//!
//! Every operation on a job looks at the whole store, most of them change
//! nothing, and one waiting workflow can weigh ten megabytes: parsing it again
//! each time cost the idle owner more than a core.
use super::{archive::Index, helpers::invalid_store, runs, types::Store};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{File, Metadata},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, Weak},
};

/// One copy for all registries of a file in this process. Every harness opens
/// its own on the same file: with a copy each, a write by one made all others
/// parse the whole store again.
#[derive(Default)]
pub(super) struct Shared {
    pub(super) store: Mutex<StoreCache>,
    pub(super) archived: Mutex<Index>,
}

/// The copy of the store at `path`, gone with its last holder.
pub(super) fn shared(path: &Path) -> Arc<Shared> {
    static OPEN: Mutex<BTreeMap<PathBuf, Weak<Shared>>> = Mutex::new(BTreeMap::new());
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(shared) = open.get(path).and_then(Weak::upgrade) {
        return shared;
    }
    open.retain(|_, shared| shared.strong_count() > 0);
    let shared = Arc::<Shared>::default();
    open.insert(path.to_owned(), Arc::downgrade(&shared));
    shared
}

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
    pub(super) pending: runs::Pending,
    pub(super) index: Option<runs::Index>,
    kept: Option<Kept>,
    #[cfg(test)]
    pub(super) parses: usize,
}

impl StoreCache {
    pub(super) fn previous(&self) -> Option<(&runs::Index, &Store)> {
        Some((self.index.as_ref()?, &self.kept.as_ref()?.store))
    }

    /// The store in the file at `path`. Writers hold the store lock; a reader without it gets the
    /// store before or after a change, never a mix.
    pub(super) fn read(&mut self, path: &Path) -> io::Result<Store> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.kept = None;
                self.index = None;
                return Ok(Store::default());
            }
            Err(error) => return Err(error),
        };
        let now = stamp(&file.metadata()?);
        if let Some(kept) = self.kept.as_ref().filter(|kept| Some(kept.stamp) == now) {
            return Ok(kept.store.clone());
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        #[cfg(test)]
        {
            self.parses += 1;
        }
        let mut index = runs::workflow(path).then(|| serde_json::from_slice::<runs::Index>(&bytes).ok()).flatten();
        let store = match &mut index {
            Some(index) => index.load(path, self.previous())?,
            None => serde_json::from_slice(&bytes).map_err(invalid_store)?,
        };
        self.index = index;
        self.keep(file, &store);
        Ok(store)
    }

    /// `file` is the visible one and holds exactly `store`.
    pub(super) fn keep(&mut self, file: File, store: &Store) {
        self.kept = file.metadata().ok().as_ref().and_then(stamp)
            .map(|stamp| Kept { stamp, store: as_read(store.clone()), _file: file });
    }
}
