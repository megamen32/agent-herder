//! The workflow store as it was last parsed, kept while its file is the same.
//!
//! The minute tick, every step of a run and every page look at the whole store, and few of them
//! change it. Parsing 15 MB for each of those cost the live owner more than a core.
use super::super::*;
use crate::file_stamp::{Stamp, stamp};
use std::{fs::File, io::Read, sync::{PoisonError, Weak}};

struct Kept {
    stamp: Stamp,
    store: Arc<WorkflowFile>,
    /// Held open, so that no later file can get the number of this one.
    _file: File,
}

#[derive(Default)]
pub(in crate::workflows) struct StoreCache {
    kept: Option<Kept>,
    #[cfg(test)]
    pub(in crate::workflows) parses: usize,
}

impl std::fmt::Debug for StoreCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("StoreCache").field("kept", &self.kept.is_some()).finish()
    }
}

/// The copy of the store at `path`, one for all its repositories in this process and gone with the last.
pub(in crate::workflows) fn shared(path: &Path) -> Arc<Mutex<StoreCache>> {
    static OPEN: Mutex<BTreeMap<PathBuf, Weak<Mutex<StoreCache>>>> = Mutex::new(BTreeMap::new());
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(shared) = open.get(path).and_then(Weak::upgrade) {
        return shared;
    }
    open.retain(|_, shared| shared.strong_count() > 0);
    let shared = Arc::default();
    open.insert(path.to_owned(), Arc::downgrade(&shared));
    shared
}

impl StoreCache {
    /// The store in the file at `path`: the one before or after a change, never a mix, because
    /// writers replace the file.
    pub(in crate::workflows) fn read(&mut self, path: &Path) -> io::Result<Arc<WorkflowFile>> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.kept = None;
                return Ok(Arc::default());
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
        let store = Arc::new(definition::file_format::decode(&bytes)?.0);
        self.kept = now.map(|stamp| Kept { stamp, store: store.clone(), _file: file });
        Ok(store)
    }
}
