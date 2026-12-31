//! Process ownership and recovery of a WAL whose name was removed or replaced.
use super::{identity, Identity, Pool, State};
use crate::application::log_queue;
use rusqlite::{
    backup::{Backup, StepResult},
    config::DbConfig,
    ffi, Connection, Error, OpenFlags, Result,
};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
}

pub(super) fn failure(code: i32, message: impl Into<String>) -> Error {
    Error::SqliteFailure(ffi::Error::new(code), Some(message.into()))
}

fn io(error: std::io::Error) -> Error {
    failure(ffi::SQLITE_IOERR, error.to_string())
}

/// Separate file: in SQLite's POSIX VFS, closing an unrelated fd to the
/// database itself would release that process's SQLite locks.
pub(super) fn claim(path: &Path, exclusive: bool) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(beside(path, ".herder-writer.lock"))
        .map_err(io)?;
    let mode = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    // SAFETY: the live File owns this descriptor for the whole call.
    if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            let message = format!(
                "Another herder owns the authority at {}; use read-only access or stop its writer first.",
                path.display(),
            );
            static REPORTED: std::sync::LazyLock<
                std::sync::Mutex<std::collections::HashSet<PathBuf>>,
            > = std::sync::LazyLock::new(Default::default);
            if REPORTED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(path.into())
            {
                log_queue::line(message.clone());
            }
            return Err(failure(ffi::SQLITE_BUSY, message));
        }
        return Err(io(error));
    }
    check_recovery_marker(path)?;
    Ok(file)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Files {
    db: Option<Identity>,
    wal: Option<Identity>,
    shm: Option<Identity>,
}

impl Files {
    fn read(path: &Path) -> Self {
        Self {
            db: identity(path),
            wal: identity(&beside(path, "-wal")),
            shm: identity(&beside(path, "-shm")),
        }
    }

    fn complete(self) -> bool {
        self.db.is_some() && self.wal.is_some() && self.shm.is_some()
    }

    /// The original DB and SHM must still be in the directory. Never
    /// checkpoint over an unfamiliar database, WAL, or shared-memory file.
    fn only_wal_missing(self, current: Self) -> bool {
        self.db == current.db && self.shm == current.shm && current.wal.is_none()
    }
}

pub(super) fn no_close_checkpoint(connection: &Connection) -> Result<()> {
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    Ok(())
}

pub(super) fn keeper(path: &Path, expected: Identity) -> Result<(Connection, Files)> {
    if identity(path) != Some(expected) {
        return Err(Error::InvalidPath(path.into()));
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    no_close_checkpoint(&db)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let _: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let files = Files::read(path);
    if files.db != Some(expected) || !files.complete() {
        return Err(failure(
            ffi::SQLITE_CANTOPEN,
            "Cannot pin the authority database and its WAL files.",
        ));
    }
    db.pragma_update(None, "synchronous", "FULL")?;
    db.busy_timeout(std::time::Duration::ZERO)?;
    Ok((db, files))
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn sync_parent(path: &Path) -> Result<()> {
    File::open(parent(path))
        .and_then(|dir| dir.sync_all())
        .map_err(io)
}

pub(super) fn check_recovery_marker(path: &Path) -> Result<()> {
    let marker = beside(path, ".herder-recovery-required");
    match marker.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io(error)),
        Ok(_) => Err(failure(
            ffi::SQLITE_CANTOPEN,
            format!(
                "Authority needs reconciliation; see {} and the authority rescue log.",
                marker.display()
            ),
        )),
    }
}

fn require_reconciliation(path: &Path, snapshot: &Path) -> Result<()> {
    use std::io::Write;
    let mut marker = tempfile::NamedTempFile::new_in(parent(path)).map_err(io)?;
    writeln!(marker, "Rescue: {}", snapshot.display()).map_err(io)?;
    marker.as_file().sync_all().map_err(io)?;
    marker
        .persist_noclobber(beside(path, ".herder-recovery-required"))
        .map_err(|error| io(error.error))?;
    sync_parent(path)
}

fn snapshot(path: &Path, source: &Connection) -> Result<PathBuf> {
    let temp = tempfile::Builder::new()
        .prefix("authority-rescue-")
        .suffix(".db")
        .tempfile_in(parent(path))
        .map_err(io)?;
    let mut copy = Connection::open_with_flags(temp.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    if !matches!(Backup::new(source, &mut copy)?.step(-1)?, StepResult::Done) {
        return Err(super::busy());
    }
    let mode: String = copy.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    if mode != "delete" {
        return Err(failure(
            ffi::SQLITE_IOERR,
            "Cannot make the authority rescue independent of SQLite sidecars.",
        ));
    }
    copy.close().map_err(|(_, error)| error)?;
    temp.as_file().sync_all().map_err(io)?;
    sync_parent(path)?;
    let (_, saved) = temp.keep().map_err(|error| io(error.error))?;
    Ok(saved)
}

impl Pool {
    /// Called with pool admission closed. All active leases must have finished
    /// (apart from the writer slot that is opening or returning its connection).
    pub(super) fn check_files(&self, state: &mut State, owns_writer_slot: bool) -> Result<()> {
        let Some(expected) = state.files else {
            return Err(failure(
                ffi::SQLITE_CANTOPEN,
                "Authority files changed; reconcile the logged rescue before restarting.",
            ));
        };
        let current = Files::read(&self.path);
        if expected == current {
            return Ok(());
        }
        if state.readers.active != 0 || state.writer.active > usize::from(owns_writer_slot) {
            return Err(super::busy());
        }

        let mut maintenance = self.maintenance.lock().unwrap_or_else(|e| e.into_inner());
        let Some(source) = maintenance.as_ref() else {
            return Err(failure(
                ffi::SQLITE_CANTOPEN,
                "Authority recovery needs its original SQLite connection.",
            ));
        };
        let saved = match snapshot(&self.path, source) {
            Ok(saved) => saved,
            Err(error) => {
                if !state.recovery_warned {
                    state.recovery_warned = true;
                    log_queue::line(format!("authority operation=rescue path={} error={error}; keeping original files open", self.path.display()));
                }
                return Err(error);
            }
        };
        state.files = None;
        state.readers.idle.clear();
        state.writer.idle.clear();

        // When just the WAL name is gone, SQLite can still checkpoint from the
        // old open WAL into the original main inode. Do not copy raw pages or
        // replace state.db: its inode is part of the authority's security pin.
        let wal_absent = || {
            expected.only_wal_missing(Files::read(&self.path))
                && matches!(beside(&self.path, "-wal").symlink_metadata(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        };
        let repaired = wal_absent()
            && source
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                    r.get::<_, i32>(0)
                })
                .is_ok_and(|busy| busy == 0)
            && wal_absent();
        let resumed = if repaired {
            drop(maintenance.take());
            keeper(&self.path, self.file).map(|(connection, files)| {
                *maintenance = Some(connection);
                state.files = Some(files);
                state.recovery_warned = false;
            })
        } else {
            Err(failure(
                ffi::SQLITE_CANTOPEN,
                "Authority changed; automatic repair would risk overwriting another file.",
            ))
        };
        let fence = if resumed.is_err() {
            require_reconciliation(&self.path, &saved).map(|()| drop(maintenance.take()))
        } else {
            Ok(())
        };
        log_queue::line(format!(
            "authority operation=rescue path={} saved={} status={}",
            self.path.display(),
            saved.display(),
            match (&resumed, fence) {
                (Ok(()), _) => "resumed".into(),
                (Err(error), Ok(())) => format!("needs reconciliation: {error}"),
                (Err(error), Err(fence)) => format!(
                    "needs reconciliation: {error}; could not write recovery marker: {fence}"
                ),
            },
        ));
        resumed
    }
}

#[test]
fn only_a_missing_wal_can_be_repaired_automatically() {
    let files = Files {
        db: Some((1, 2)),
        wal: Some((1, 3)),
        shm: Some((1, 4)),
    };
    assert!(files.complete());
    let missing = Files { wal: None, ..files };
    assert!(!missing.complete());
    assert!(files.only_wal_missing(missing));
    assert!(!files.only_wal_missing(files));
    assert!(!files.only_wal_missing(Files {
        db: Some((1, 5)),
        ..missing
    }));
    assert!(!files.only_wal_missing(Files {
        shm: None,
        ..missing
    }));
}

#[test]
fn sidecars_are_beside_the_database() {
    assert_eq!(
        beside(Path::new("/a/state.db"), "-wal"),
        Path::new("/a/state.db-wal")
    );
}

pub(super) fn check_paths(pool: &Pool, state: &State) -> Result<()> {
    match state.files {
        Some(files) if files == Files::read(&pool.path) => Ok(()),
        Some(_) => Err(super::busy()),
        None => Err(failure(
            ffi::SQLITE_CANTOPEN,
            "Authority files changed; reconcile the logged rescue before restarting.",
        )),
    }
}
