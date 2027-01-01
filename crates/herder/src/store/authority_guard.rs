//! Lifetime lock for the authority writer. It is not SQLite's transaction lock
//! and it is not the per-operation target gate. Do not remove the lock file.
use rusqlite::{ffi, Error, Result};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
};

static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Weak<File>>>> = LazyLock::new(Default::default);

pub(super) fn acquire(path: &Path) -> Result<Arc<File>> {
    let canonical = fs::canonicalize(path).map_err(store_io)?;
    let lock_path = lock_name(&canonical).ok_or_else(|| Error::InvalidPath(canonical.clone()))?;
    let mut locks = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(lock) = locks.get(&lock_path).and_then(Weak::upgrade) {
        return Ok(lock);
    }
    let file = open(&lock_path, &canonical).map_err(store_io)?;
    if let Err(error) = file.try_lock() {
        let error: io::Error = error.into();
        if error.kind() == io::ErrorKind::WouldBlock {
            return Err(Error::SqliteFailure(
                ffi::Error::new(ffi::SQLITE_BUSY),
                Some(format!(
                    "authority {} is in use by another herder; open it read-only or stop the writer first",
                    canonical.display()
                )),
            ));
        }
        return Err(store_io(error));
    }
    let lock = Arc::new(file);
    locks.insert(lock_path, Arc::downgrade(&lock));
    Ok(lock)
}

fn lock_name(database: &Path) -> Option<PathBuf> {
    // Keep the lock out of the state.db* glob used to save database files.
    let mut name = std::ffi::OsString::from(".");
    name.push(database.file_name()?);
    name.push(".writer-lock");
    Some(database.with_file_name(name))
}

fn open(path: &Path, database: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "authority writer lock is not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1
            || meta.uid() != fs::metadata(database)?.uid()
            || meta.mode() & 0o077 != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "authority writer lock must be private",
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = database;
    Ok(file)
}

pub(super) fn store_io(error: io::Error) -> Error {
    Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_IOERR), Some(error.to_string()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn writer_lock_has_its_own_name() {
        use std::path::Path;
        assert_eq!(
            super::lock_name(Path::new("/a/state.db")).as_deref(),
            Some(Path::new("/a/.state.db.writer-lock"))
        );
        assert_eq!(super::lock_name(Path::new("/")), None);
    }

    #[test]
    fn writer_lock_io_errors_keep_the_operator_message() {
        let error = super::store_io(std::io::Error::other("writer lock is not writable"));
        assert!(error.to_string().contains("writer lock is not writable"));
    }
}
