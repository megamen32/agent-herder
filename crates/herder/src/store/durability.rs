//! Who waits for the disk. One writer serves the whole owner, and a saturated
//! disk holds one `fsync` for minutes: whoever needs a commit on the disk waits
//! for it after giving the writer back.
use super::Writer;
use std::{ffi::OsString, fs::File, io, path::{Path, PathBuf}};

impl Writer {
    /// Until this writer is given back its commits do not wait for the disk. A
    /// crash of the process loses nothing, a power cut may lose the last of
    /// them. Before an effect that must not repeat, call [`reach_disk`].
    /// Not inside a transaction: SQLite ignores the change there.
    pub(crate) fn without_waiting(&self) -> rusqlite::Result<()> {
        self.connection().pragma_update(None, "synchronous", "NORMAL")
    }
}

/// What every writer does unless it says otherwise.
pub(super) fn wait_again(connection: &rusqlite::Connection) -> rusqlite::Result<()> {
    connection.pragma_update(None, "synchronous", "FULL")
}

fn log_path(database: &Path) -> PathBuf {
    let mut path = OsString::from(database);
    path.push("-wal");
    path.into()
}

/// Run a wait for the disk without taking one of the few threads that serve
/// everything else: the runtime moves its other tasks to a fresh thread. The
/// one-thread runtimes of small programs have nowhere to move them.
pub(crate) fn aside<T>(wait: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current().map(|runtime| runtime.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(wait),
        _ => wait(),
    }
}

/// Wait until every commit made so far is on the disk, without the writer. No
/// log means that SQLite moved it into the database, which it syncs first.
pub(crate) fn reach_disk(database: &Path) -> io::Result<()> {
    #[cfg(test)]
    REACHED.with(|reached| reached.set(reached.get() + 1));
    super::authority::check_durable(database)?;
    match File::open(log_path(database)) {
        Ok(log) => aside(|| log.sync_data()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }?;
    // A missing log only proves durability if the original connection still
    // names its files. Otherwise it may have committed to an unlinked WAL.
    super::authority::check_durable(database)
}

#[cfg(test)]
thread_local!(pub(crate) static REACHED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });

#[test]
fn the_log_lies_beside_the_database() {
    assert_eq!(log_path(Path::new("/a/state.db")), Path::new("/a/state.db-wal"));
}
