//! Who waits for the disk. One writer serves the whole owner, and a saturated
//! disk holds one `fsync` for minutes: whoever needs a commit on the disk waits
//! for it after giving the writer back.
use super::authority::{check_named_files, wal_files::wal_path};
use super::Writer;
use std::{fs::File, io, path::Path};

impl Writer {
    /// Until this writer is given back its commits do not wait for the disk. A
    /// crash of the process loses nothing, a power cut may lose the last of
    /// them. Before an effect that must not repeat, call [`reach_disk`].
    /// Not inside a transaction: SQLite ignores the change there.
    pub(crate) fn without_waiting(&self) -> rusqlite::Result<()> {
        self.connection()
            .pragma_update(None, "synchronous", "NORMAL")
    }
}

/// What every writer does unless it says otherwise.
pub(super) fn wait_again(connection: &rusqlite::Connection) -> rusqlite::Result<()> {
    connection.pragma_update(None, "synchronous", "FULL")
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

/// Wait until every commit made so far is on the disk, without the writer.
/// For an unregistered store an absent WAL may be normal. For a live owner
/// verify its file generation before and after the sync.
pub(crate) fn reach_disk(database: &Path) -> io::Result<()> {
    #[cfg(test)]
    REACHED.with(|reached| reached.set(reached.get() + 1));
    let check = || check_named_files(database).map_err(io::Error::other);
    check()?;
    match File::open(wal_path(database)) {
        Ok(log) => aside(|| log.sync_data())?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    check()
}

#[cfg(test)]
thread_local!(pub(crate) static REACHED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
