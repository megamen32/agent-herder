//! Keep one SQLite connection on the original files for the lifetime of the
//! owner, and retain a second *name*, not a copy, for its open WAL.
use super::{identity, Identity};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, Error, OpenFlags, Result,
};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

fn sqlite_error(message: impl Into<String>) -> Error {
    Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
        Some(message.into()),
    )
}

fn suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
}

#[test]
fn suffix_keeps_the_database_extension() {
    assert_eq!(
        suffix(Path::new("x/state.db"), "-wal"),
        Path::new("x/state.db-wal")
    );
}

/// Cooperating writers take shared admission before SQLite opens. A live
/// owner holds the exclusive admission lock. A separate inode is essential:
/// closing a raw FD on SQLite's main file would drop its POSIX locks.
pub(super) fn admission(path: &Path, owner: bool) -> Result<File> {
    let lock = (|| {
        let path = suffix(&path.canonicalize()?, ".herder-writer.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("writer lock is not a regular file"));
        }
        let mode = if owner { libc::LOCK_EX } else { libc::LOCK_SH };
        // SAFETY: the File owns a valid descriptor throughout the call.
        if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(file)
    })();
    lock.map_err(|error| {
        let reason = if error.kind() == io::ErrorKind::WouldBlock {
            "another process owns the authority writer; use the running herder or open read-only"
                .into()
        } else {
            format!("cannot acquire authority writer lock: {error}")
        };
        sqlite_error(format!("{reason}: {}", path.display()))
    })
}

/// Includes WAL hard links; SQLite's main file must remain single-linked.
fn sidecar(path: &Path) -> io::Result<Identity> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.nlink() == 0 {
        return Err(io::Error::other("not a linked regular SQLite sidecar"));
    }
    Ok((meta.dev(), meta.ino()))
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    None,
    MissingWal,
    Replaced,
}

fn change(main_and_shm_match: bool, wal_matches: bool, wal_missing: bool) -> Change {
    if !main_and_shm_match {
        Change::Replaced
    } else if wal_matches {
        Change::None
    } else if wal_missing {
        Change::MissingWal
    } else {
        Change::Replaced
    }
}

#[test]
fn only_a_missing_wal_beside_the_original_files_can_be_relinked() {
    assert_eq!(change(true, true, false), Change::None);
    assert_eq!(change(true, false, true), Change::MissingWal);
    assert_eq!(change(true, false, false), Change::Replaced);
    assert_eq!(change(false, false, true), Change::Replaced);
}

pub(super) struct Files {
    // Drop the connection before releasing admission.
    db: Connection,
    _owner: File,
    _pin_dir: tempfile::TempDir,
    pin: PathBuf,
    main: Identity,
    shm: Identity,
    wal: Identity,
    snapshot_pending: bool,
    blocked: bool,
    reported_failure: bool,
}

impl Files {
    pub(super) fn open(path: &Path, main: Identity) -> Result<(Self, Connection)> {
        let _owner = admission(path, true)?;
        if identity(path) != Some(main) {
            return Err(Error::InvalidPath(path.into()));
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(sqlite_error(
                "could not enable WAL for the authority writer",
            ));
        }
        db.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )?;
        // Touch the pager so this connection holds SQLite's main-file SHARED
        // lock even between transactions, and has opened the WAL and SHM.
        db.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
        let pin_dir = tempfile::Builder::new()
            .prefix(".herder-wal-pin-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(parent(path))
            .map_err(io_error)?;
        let pin = pin_dir.path().join("wal");
        let wal_path = suffix(path, "-wal");
        let wal = sidecar(&wal_path).map_err(io_error)?;
        let shm = sidecar(&suffix(path, "-shm")).map_err(io_error)?;
        fs::hard_link(&wal_path, &pin).map_err(io_error)?;
        File::open(pin_dir.path())
            .and_then(|dir| dir.sync_all())
            .map_err(io_error)?;
        File::open(parent(path))
            .and_then(|dir| dir.sync_all())
            .map_err(io_error)?;
        let checkpoint = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        checkpoint.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )?;
        checkpoint.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
        if identity(path) != Some(main)
            || sidecar(&pin).ok() != Some(wal)
            || sidecar(&wal_path).ok() != Some(wal)
            || sidecar(&suffix(path, "-shm")).ok() != Some(shm)
        {
            return Err(sqlite_error(
                "authority files changed while taking ownership",
            ));
        }
        Ok((
            Self {
                db,
                _owner,
                _pin_dir: pin_dir,
                pin,
                main,
                shm,
                wal,
                snapshot_pending: false,
                blocked: false,
                reported_failure: false,
            },
            checkpoint,
        ))
    }

    /// Check before lending or opening a connection, and before checkpointing.
    /// Never replace an entry left by a concurrent restore or a second writer.
    pub(super) fn check(&mut self, path: &Path) -> Result<()> {
        let wal_path = suffix(path, "-wal");
        let observed = sidecar(&wal_path);
        let matching = identity(path) == Some(self.main)
            && sidecar(&suffix(path, "-shm")).ok() == Some(self.shm);
        match change(
            matching,
            observed.as_ref().is_ok_and(|id| *id == self.wal),
            observed.is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
        ) {
            Change::None => (),
            Change::MissingWal if !self.blocked => {
                self.snapshot_pending = true;
                if self.relink(path, &wal_path).is_err() {
                    self.blocked = true;
                }
            }
            _ => {
                self.snapshot_pending |= !self.blocked;
                self.blocked = true;
            }
        }
        if self.snapshot_pending {
            match self.snapshot(path) {
                Ok(snapshot) => {
                    self.snapshot_pending = false;
                    self.reported_failure = false;
                    let action = if self.blocked {
                        "writes paused; inspect the replacement before restarting"
                    } else {
                        "original WAL name restored"
                    };
                    log(format!("{action}; saved {}", snapshot.display()), path);
                }
                Err(error) if !self.reported_failure => {
                    self.reported_failure = true;
                    log(
                        format!(
                            "could not save recovery snapshot yet: {error}; WAL pin {}",
                            self.pin.display()
                        ),
                        path,
                    );
                }
                Err(_) => (),
            }
        }
        if self.blocked {
            return Err(sqlite_error("authority files changed on disk; writes paused, see the recovery log before restarting"));
        }
        Ok(())
    }

    fn relink(&self, path: &Path, wal_path: &Path) -> io::Result<()> {
        if sidecar(&self.pin)? != self.wal {
            return Err(io::Error::other("WAL pin changed"));
        }
        fs::hard_link(&self.pin, wal_path)?;
        if identity(path) != Some(self.main)
            || sidecar(&suffix(path, "-shm"))? != self.shm
            || sidecar(wal_path)? != self.wal
        {
            return Err(io::Error::other("authority changed during WAL restoration"));
        }
        // The restored name must survive a restart, not just exist in RAM.
        File::open(parent(path))?.sync_all()
    }

    fn snapshot(&self, path: &Path) -> Result<PathBuf> {
        let staging = tempfile::Builder::new()
            .prefix(".herder-recovery-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(parent(path))
            .map_err(io_error)?;
        let partial = staging.path().join("recovered.sqlite.tmp");
        let snapshot = staging.path().join("recovered.sqlite");
        {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&partial)
                .map_err(io_error)?;
            let mut dest =
                Connection::open_with_flags(&partial, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            if !matches!(
                Backup::new(&self.db, &mut dest)?.step(-1)?,
                StepResult::Done
            ) {
                return Err(sqlite_error("authority snapshot busy; will retry"));
            }
            dest.close().map_err(|(_, error)| error)?;
            file.sync_all().map_err(io_error)?;
        }
        fs::rename(&partial, &snapshot).map_err(io_error)?;
        File::open(staging.path())
            .and_then(|dir| dir.sync_all())
            .map_err(io_error)?;
        File::open(parent(path))
            .and_then(|dir| dir.sync_all())
            .map_err(io_error)?;
        let _ = staging.keep();
        Ok(snapshot)
    }
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[test]
fn parent_of_a_relative_leaf_is_the_working_directory() {
    assert_eq!(parent(Path::new("state.db")), Path::new("."));
    assert_eq!(parent(Path::new("owner/state.db")), Path::new("owner"));
}

fn io_error(error: io::Error) -> Error {
    sqlite_error(format!("authority file operation: {error}"))
}

fn log(message: String, path: &Path) {
    crate::application::log_queue::line(format!(
        "authority operation=recover path={} {message}",
        path.display()
    ));
}
