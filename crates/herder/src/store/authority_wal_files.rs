//! The named files must still describe the live SQLite handle. In particular,
//! absence of "-wal" is NOT evidence that its transactions were checkpointed.
use super::{busy, wal, Identity, Pool, State};
use crate::application::log_queue;
use rusqlite::{
    backup::{Backup, StepResult},
    config::DbConfig,
    ffi, Connection, Error, OpenFlags, Result,
};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Name {
    File(Identity),
    Missing,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Health {
    Named,
    MissingSidecar,
    Displaced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Files([Name; 3]);

fn health(expected: Files, names: Files) -> Health {
    if names == expected {
        Health::Named
    } else if names.0[0] == expected.0[0]
        && (names.0[1] == Name::Missing || names.0[1] == expected.0[1])
        && (names.0[2] == Name::Missing || names.0[2] == expected.0[2])
    {
        Health::MissingSidecar
    } else {
        Health::Displaced
    }
}

#[test]
fn only_missing_sidecars_can_be_repaired_in_place() {
    use Name::*;
    let (main, wal, shm, new) = (File((1, 2)), File((1, 3)), File((1, 4)), File((1, 5)));
    let expected = Files([main, wal, shm]);
    for (observed, want) in [
        ([main, wal, shm], Health::Named),
        ([main, Missing, shm], Health::MissingSidecar),
        ([main, new, shm], Health::Displaced),
        ([main, Other, shm], Health::Displaced),
        ([new, wal, shm], Health::Displaced),
        ([Missing, wal, shm], Health::Displaced),
        ([main, Missing, new], Health::Displaced),
        ([main, wal, Missing], Health::MissingSidecar),
        ([main, Missing, Missing], Health::MissingSidecar),
    ] {
        assert_eq!(health(expected, Files(observed)), want);
    }
}

pub(in crate::store) fn wal_path(db: &Path) -> PathBuf {
    sidecar(db, "-wal")
}

fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(db);
    name.push(suffix);
    name.into()
}

#[test]
fn sidecars_extend_the_database_name() {
    assert_eq!(
        wal_path(Path::new("/x/state.db")),
        Path::new("/x/state.db-wal")
    );
    assert_eq!(
        sidecar(Path::new("/x/state.db"), "-shm"),
        Path::new("/x/state.db-shm")
    );
}

fn named(path: &Path) -> Name {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && m.nlink() == 1 => Name::File((m.dev(), m.ino())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Name::Missing,
        _ => Name::Other,
    }
}

impl Files {
    fn observe(db: &Path) -> Self {
        Self([named(db), named(&wal_path(db)), named(&sidecar(db, "-shm"))])
    }

    pub(super) fn health(self, db: &Path) -> Health {
        health(self, Self::observe(db))
    }
}

fn failure(code: i32, message: impl Into<String>) -> Error {
    Error::SqliteFailure(ffi::Error::new(code), Some(message.into()))
}

pub(super) fn no_close_checkpoint(db: &Connection) -> Result<()> {
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn pin_main(path: &Path, file: Identity) -> io::Result<File> {
    use std::os::fd::AsRawFd;
    let db = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let m = db.metadata()?;
    if m.nlink() != 1 || (m.dev(), m.ino()) != file {
        return Err(io::Error::other("authority database changed during open"));
    }
    // SQLite's Unix WAL close requires an EXCLUSIVE lock over the entire
    // SHARED range; one shared byte is enough to deny that operation, also
    // for older binaries and external SQLite clients. WAL reads and writes
    // use separate SHM locks. OFD ownership survives an unrelated close(2)
    // on this inode, which would drop this process's ordinary POSIX locks.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_RDLCK as _;
    lock.l_whence = libc::SEEK_SET as _;
    lock.l_start = 0x4000_0002; // SQLite default PENDING_BYTE + 2 = SHARED_FIRST
    lock.l_len = 1;
    // SAFETY: db owns the descriptor and lock is initialized for this command.
    if unsafe { libc::fcntl(db.as_raw_fd(), libc::F_OFD_SETLK, &lock) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(db)
}

pub(super) struct Disk {
    pub(super) checkpoint: Mutex<Checkpoint>,
    // Drop the SQLite handle before allowing another process to take the
    // exclusive main-file lock.
    #[cfg(target_os = "linux")]
    _pin: File,
}

impl Disk {
    pub(super) fn open(path: &Path, file: Identity) -> Result<(Self, Files)> {
        #[cfg(target_os = "linux")]
        let pin = pin_main(path, file).map_err(|error| {
            failure(
                ffi::SQLITE_CANTOPEN,
                format!(
                    "Cannot protect the live authority WAL for {}: {error}",
                    path.display()
                ),
            )
        })?;
        let (db, files) = open_checkpoint(path, file)?;
        Ok((
            Self {
                checkpoint: Mutex::new(Checkpoint {
                    db: Some(db),
                    saved: false,
                    warned: false,
                }),
                #[cfg(target_os = "linux")]
                _pin: pin,
            },
            files,
        ))
    }
}

fn open_checkpoint(path: &Path, file: Identity) -> Result<(Connection, Files)> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    no_close_checkpoint(&db)?;
    db.busy_timeout(std::time::Duration::ZERO)?;
    // Read through the pager now: journal_mode alone does not open the WAL.
    let _: i32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let files = Files::observe(path);
    if !matches!(files.0, [Name::File(id), Name::File(_), Name::File(_)] if id == file) {
        return Err(Error::InvalidPath(path.into()));
    }
    Ok((db, files))
}

pub(super) struct Checkpoint {
    db: Option<Connection>,
    saved: bool,
    warned: bool,
}

impl Checkpoint {
    pub(super) fn passive(&self) -> Result<()> {
        self.db.as_ref().map_or(Ok(()), |db| {
            db.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))
        })
    }

    /// The caller stopped admissions and all leases are back. Do not open
    /// SQLite by name while its WAL may no longer be the WAL we are using.
    pub(super) fn recover(
        &mut self,
        path: &Path,
        main: Identity,
        files: &mut Option<Files>,
        drain: impl FnOnce(),
    ) -> Result<()> {
        if let (Some(expected), Some(db)) = (*files, &self.db) {
            let displaced = expected.health(path);
            if displaced == Health::Named {
                return Ok(());
            }
            if !self.saved {
                let snapshot = match save(db, path) {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        if !self.warned {
                            self.warned = true;
                            log_queue::line(format!(
                                "authority operation=wal_rescue path={} snapshot_failed={error}",
                                path.display()
                            ));
                        }
                        return Err(error);
                    }
                };
                self.saved = true;
                log_queue::line(format!(
                    "authority operation=wal_rescue path={} files={displaced:?} saved={}",
                    path.display(),
                    snapshot.display()
                ));
            }
            if expected.health(path) != Health::MissingSidecar {
                return Err(failure(
                    ffi::SQLITE_CANTOPEN,
                    "Authority files were replaced; a recovery copy was saved. The replacement was not opened.",
                ));
            }
            // FULL uses the original open WAL, not a new WAL created at its
            // old path. FULL synchronous mode also covers NORMAL-mode writes.
            db.pragma_update(None, "synchronous", "FULL")?;
            let (was_busy, pages, moved): (i32, i32, i32) =
                db.query_row("PRAGMA wal_checkpoint(FULL)", [], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?;
            if !matches!((was_busy, pages, moved), (0, n, m) if n >= 0 && n == m) {
                return Err(busy());
            }
            if expected.health(path) != Health::MissingSidecar {
                return Err(Error::InvalidPath(path.into()));
            }
            drain();
            // The main inode stays the same: HumanStop binds it to its gate.
            // Closing all the old SQLite handles releases the deleted WAL.
            self.db.take();
            *files = None;
        }
        if named(path) != Name::File(main) {
            return Err(Error::InvalidPath(path.into()));
        }
        let (db, names) = open_checkpoint(path, main)?;
        self.db = Some(db);
        self.saved = false;
        self.warned = false;
        *files = Some(names);
        Ok(())
    }
}

fn save(source: &Connection, db: &Path) -> Result<PathBuf> {
    let io_error = |e: io::Error| failure(ffi::SQLITE_IOERR, e.to_string());
    let dir = db.parent().ok_or_else(|| Error::InvalidPath(db.into()))?;
    let scratch = tempfile::Builder::new()
        .prefix("authority-rescue-")
        .tempdir_in(dir)
        .map_err(io_error)?;
    let partial = scratch.path().join(".state.db.partial");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&partial)
        .map_err(io_error)?;
    let mut destination = Connection::open(&partial)?;
    {
        let copy = Backup::new(source, &mut destination)?;
        if !matches!(copy.step(-1)?, StepResult::Done) {
            return Err(busy());
        }
    }
    // The copy is standalone, with no sidecars needed for a restore.
    let mode: String = destination.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    if mode != "delete" {
        return Err(failure(
            ffi::SQLITE_IOERR,
            "Cannot close the authority recovery copy journal",
        ));
    }
    drop(destination);
    File::open(&partial)
        .and_then(|f| f.sync_all())
        .map_err(io_error)?;
    fs::rename(&partial, scratch.path().join("state.db")).map_err(io_error)?;
    File::open(scratch.path())
        .and_then(|f| f.sync_all())
        .map_err(io_error)?;
    File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(io_error)?;
    Ok(scratch.keep().join("state.db"))
}
impl Pool {
    pub(super) fn named(&self, state: &State) -> bool {
        state
            .files
            .is_some_and(|files| files.health(&self.path) == Health::Named)
    }

    pub(super) fn recover_if_needed(&self, state: &mut State) -> Result<()> {
        if self.named(state) {
            return Ok(());
        }
        if state.readers.active != 0 || state.writer.active != 0 {
            return Err(busy());
        }
        let _gate = self
            .gate
            .as_ref()
            .map(|(path, (dev, ino))| {
                crate::application::target_gate::acquire_pinned(path, *dev, *ino).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::WouldBlock {
                        busy()
                    } else {
                        Error::SqliteFailure(
                            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                            Some(format!(
                                "Cannot recover authority without its pinned gate: {error}"
                            )),
                        )
                    }
                })
            })
            .transpose()?;
        self.disk
            .checkpoint
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recover(&self.path, self.file, &mut state.files, || {
                state.readers.idle.clear();
                state.writer.idle.clear();
            })
    }

    pub(super) fn maintain(&self, checkpoint: bool) {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if self.recover_if_needed(&mut state).is_err() || !checkpoint {
                return;
            }
        }
        // Do not keep the admissions mutex while SQLite syncs the checkpoint.
        let result = self
            .disk
            .checkpoint
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .passive();
        if let Err(error) = result {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            // If a file disappeared since the preflight, recovery owns this
            // report. Do not start a path-based checkpoint or spam I/O errors.
            if self.named(&state) {
                wal::report(&error);
            }
        }
    }
}
