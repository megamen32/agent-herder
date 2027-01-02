//! Keep recovery links to the WAL and its lock/index file. Restoring a missing
//! name (never replacing a different file) puts all SQLite handles back on the
//! same inodes, without replaying a transaction or changing the authority fence.
use super::{identity, Identity};
use rusqlite::{ffi, Connection, Error, OpenFlags, Result};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub(super) fn explain(message: impl std::fmt::Display) -> Error {
    Error::SqliteFailure(
        ffi::Error::new(ffi::SQLITE_CANTOPEN),
        Some(message.to_string()),
    )
}

fn suffix(path: &Path, tail: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(tail);
    name.into()
}

#[test]
fn suffix_preserves_the_database_extension() {
    assert_eq!(
        suffix(Path::new("/x/state.db"), "-wal"),
        Path::new("/x/state.db-wal")
    );
}

/// An owner holds the exclusive lease. Offline tools can share a lease with
/// one another, but must not open read-write while an owner serves this path.
/// This is separate from SQLite's locks and from the per-operation gate.
#[cfg(unix)]
pub(super) fn process_lock(path: &Path, exclusive: bool) -> Result<File> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(suffix(path, ".herder-owner-lock"))
        .map_err(explain)?;
    let mode = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    // SAFETY: the live file owns this descriptor until the lease is dropped.
    if unsafe { libc::flock(lock.as_raw_fd(), mode | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        return Err(explain(if error.kind() == io::ErrorKind::WouldBlock {
            format!(
                "authority {} already has a writer; use the read-only path",
                path.display()
            )
        } else {
            format!("cannot lock authority {}: {error}", path.display())
        }));
    }
    Ok(lock)
}

#[cfg(not(unix))]
pub(super) fn process_lock(_: &Path, _: bool) -> Result<File> {
    Err(explain("authority file locking requires Unix"))
}

pub(super) fn persist_wal(db: &Connection) -> Result<()> {
    let mut enabled: std::ffi::c_int = 1;
    // SAFETY: SQLite expects a pointer to an int for PERSIST_WAL on the
    // live main database. It does not keep the pointer.
    let rc = unsafe {
        ffi::sqlite3_file_control(
            db.handle(),
            c"main".as_ptr(),
            ffi::SQLITE_FCNTL_PERSIST_WAL,
            (&mut enabled as *mut std::ffi::c_int).cast(),
        )
    };
    if rc == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(Error::SqliteFailure(
            ffi::Error::new(rc),
            Some("cannot keep authority WAL on close".into()),
        ))
    }
}

#[cfg(unix)]
fn file_id(path: &Path) -> io::Result<Option<Identity>> {
    use std::os::unix::fs::MetadataExt;
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(Some((meta.dev(), meta.ino()))),
        Ok(_) => Err(io::Error::other(format!(
            "{} is not a regular file",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(not(unix))]
fn file_id(_: &Path) -> io::Result<Option<Identity>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "authority file identity requires Unix",
    ))
}

struct Sidecar {
    live: PathBuf,
    anchor: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
enum LinkAction {
    Keep,
    Restore,
    Conflict,
}

fn link_action(expected: Identity, actual: Option<Identity>) -> LinkAction {
    match actual {
        None => LinkAction::Restore,
        Some(found) if found == expected => LinkAction::Keep,
        Some(_) => LinkAction::Conflict,
    }
}

#[test]
fn only_absent_names_can_be_restored() {
    let pinned = (1, 2);
    assert_eq!(link_action(pinned, None), LinkAction::Restore);
    assert_eq!(link_action(pinned, Some(pinned)), LinkAction::Keep);
    assert_eq!(link_action(pinned, Some((1, 3))), LinkAction::Conflict);
}

impl Sidecar {
    fn new(db: &Path, (device, inode): Identity, tail: &str) -> Self {
        Self {
            live: suffix(db, tail),
            anchor: suffix(db, &format!(".herder-keep-{device:x}-{inode:x}{tail}")),
        }
    }

    fn restore(&self, expected: Identity) -> io::Result<bool> {
        match link_action(expected, file_id(&self.live)?) {
            LinkAction::Keep => Ok(false),
            LinkAction::Conflict => Err(io::Error::other(format!(
                "{} was replaced; not overwriting it",
                self.live.display()
            ))),
            LinkAction::Restore => {
                if file_id(&self.anchor)? != Some(expected) {
                    return Err(io::Error::other(format!(
                        "recovery link {} changed",
                        self.anchor.display()
                    )));
                }
                match fs::hard_link(&self.anchor, &self.live) {
                    Ok(()) => Ok(true),
                    Err(error)
                        if error.kind() == io::ErrorKind::AlreadyExists
                            && file_id(&self.live)? == Some(expected) =>
                    {
                        Ok(false)
                    }
                    Err(error) => Err(error),
                }
            }
        }
    }
}

fn sidecars(path: &Path, id: Identity) -> [Sidecar; 2] {
    [
        Sidecar::new(path, id, "-wal"),
        Sidecar::new(path, id, "-shm"),
    ]
}

/// Check before even an offline SQLite open: on a crash immediately following
/// an unlink the directory may not have been healed yet.
pub(super) fn before_offline_open(path: &Path, read: bool) -> Result<()> {
    let Some(id) = identity(path) else {
        return Ok(());
    };
    for file in sidecars(path, id) {
        if let Some(expected) = file_id(&file.anchor).map_err(explain)? {
            if read && file_id(&file.live).map_err(explain)? != Some(expected) {
                return Err(explain(format!(
                    "authority {} needs its owner to recover its files",
                    path.display()
                )));
            }
            if !read {
                file.restore(expected).map_err(explain)?;
            }
        }
    }
    Ok(())
}

pub(super) struct Files {
    db: PathBuf,
    id: Identity,
    sidecars: [(Sidecar, Identity); 2],
    incident: Mutex<Incident>,
    // Drop the SQLite keeper before releasing the process lease.
    pub(super) keeper: Mutex<Connection>,
    _lease: File,
}

#[derive(Default)]
struct Incident {
    pending: bool,
    blocked: Option<String>,
}

impl Files {
    pub(super) fn start(db: &Path, id: Identity) -> Result<Self> {
        let lease = process_lock(db, true)?;
        before_offline_open(db, false)?;
        let keeper = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        persist_wal(&keeper)?;
        let mode: String = keeper.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(explain(format!(
                "authority {} did not enter WAL mode",
                db.display()
            )));
        }
        // Open the pager and WAL before capturing the names. The keeper stays
        // open even when the pool has never lent a connection.
        keeper.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
        let pin = |file: Sidecar| -> Result<_> {
            let expected = file_id(&file.live).map_err(explain)?.ok_or_else(|| {
                explain(format!("missing authority file {}", file.live.display()))
            })?;
            match file_id(&file.anchor).map_err(explain)? {
                None => fs::hard_link(&file.live, &file.anchor).map_err(explain)?,
                Some(found) if found == expected => {}
                Some(_) => {
                    return Err(explain(format!(
                        "conflicting recovery link {}",
                        file.anchor.display()
                    )))
                }
            }
            Ok((file, expected))
        };
        let [wal, shm] = sidecars(db, id);
        let sidecars = [pin(wal)?, pin(shm)?];
        sync_directory(db).map_err(explain)?;
        if identity(db) != Some(id) {
            return Err(explain(format!(
                "authority {} changed during startup",
                db.display()
            )));
        }
        Ok(Self {
            db: db.into(),
            id,
            sidecars,
            incident: Mutex::new(Incident::default()),
            keeper: Mutex::new(keeper),
            _lease: lease,
        })
    }

    pub(super) fn check(&self) -> Result<()> {
        let mut incident = self.incident.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(message) = &incident.blocked {
            return Err(explain(message));
        }
        let inspect = || -> io::Result<bool> {
            if identity(&self.db) != Some(self.id) {
                return Err(io::Error::other(
                    "database file was removed or replaced; not rebinding the authority",
                ));
            }
            let mut repaired = false;
            for (file, id) in &self.sidecars {
                if file_id(&file.anchor)? != Some(*id) {
                    return Err(io::Error::other(format!(
                        "recovery link {} changed",
                        file.anchor.display()
                    )));
                }
                repaired |= file.restore(*id)?;
            }
            if repaired {
                sync_directory(&self.db)?;
            }
            Ok(repaired)
        };
        match inspect() {
            Ok(repaired) => {
                incident.pending |= repaired;
                Ok(())
            }
            Err(error) => {
                let message = format!("authority {}: {error}", self.db.display());
                incident.blocked = Some(message.clone());
                incident.pending = true;
                Err(explain(message))
            }
        }
    }

    /// Check independently of write traffic. Never run a path-based checkpoint
    /// after a conflict. The open keeper is the source of the rescue snapshot.
    pub(super) fn maintain(&self, checkpoint: bool) -> Result<()> {
        let healthy = self.check().is_ok();
        let event = {
            let mut incident = self.incident.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut incident.pending).then(|| incident.blocked.clone())
        };
        if let Some(blocked) = event {
            let keeper = self.keeper.lock().unwrap_or_else(|e| e.into_inner());
            let state = blocked
                .as_deref()
                .unwrap_or("restored missing WAL/SHM name");
            let saved = match save(&self.db, &keeper) {
                Ok(snapshot) => format!("saved={}", snapshot.display()),
                Err(error) => format!("snapshot_failed={error}"),
            };
            crate::application::log_queue::line(format!(
                "authority operation=file_recovery database={} state={state} {saved}",
                self.db.display()
            ));
        } else if healthy && checkpoint {
            self.keeper
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))?;
        }
        Ok(())
    }
}

fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?
    .sync_all()
}

fn save(path: &Path, source: &Connection) -> Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let scratch = tempfile::Builder::new()
        .prefix("authority-rescue-")
        .tempdir_in(parent)
        .map_err(explain)?;
    let target = scratch.path().join("state.db");
    let mut dest = Connection::open(&target)?;
    let backup = rusqlite::backup::Backup::new(source, &mut dest)?;
    if backup.step(-1)? != rusqlite::backup::StepResult::Done {
        return Err(explain("SQLite snapshot was busy"));
    }
    drop(backup);
    dest.close().map_err(|(_, error)| error)?;
    File::open(&target)
        .and_then(|f| f.sync_all())
        .map_err(explain)?;
    sync_directory(&target).map_err(explain)?;
    let target = scratch.keep().join("state.db");
    File::open(parent)
        .and_then(|f| f.sync_all())
        .map_err(explain)?;
    Ok(target)
}
