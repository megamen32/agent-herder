//! Own the SQLite WAL incarnation, not just the database pathname.
use super::{identity, Connection, Error, Identity, OpenFlags, Result};
use rusqlite::{config::DbConfig, ffi};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
};

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(suffix);
    name.into()
}

#[test]
fn sidecars_do_not_replace_the_database_extension() {
    assert_eq!(
        sidecar(Path::new("/a/state.db"), "-wal"),
        Path::new("/a/state.db-wal")
    );
}

pub(super) fn refusal(reason: impl std::fmt::Display) -> Error {
    Error::SqliteFailure(
        ffi::Error::new(ffi::SQLITE_CANTOPEN),
        Some(reason.to_string()),
    )
}

/// A live owner takes an exclusive lease; standalone maintenance writers
/// share the lock only while no live owner has it. Do not remove the lockfile.
pub(super) fn writer_lock(db: &Path, own: bool) -> Result<File> {
    let path = sidecar(db, ".writer-lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&path).map_err(refusal)?;
    let result = if own {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    match result {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(refusal(format_args!(
            "authority already has a writer for {}; open it read-only or stop the other writer first",
            db.display()
        ))),
        Err(std::fs::TryLockError::Error(error)) => Err(refusal(error)),
    }
}

pub(super) fn standalone_writer(path: &Path) -> Result<File> {
    let lock = writer_lock(path, false)?;
    check_saved_wal(path)?;
    Ok(lock)
}

pub(super) fn check_saved_wal(path: &Path) -> Result<()> {
    let anchor = sidecar(path, "-wal.anchor");
    let anchor_id = match file_id(&anchor) {
        Ok(id) => id,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(refusal(error)),
    };
    if file_id(&sidecar(path, "-wal")).ok() != Some(anchor_id) {
        return Err(refusal(format_args!(
            "authority WAL differs from {}; retained both paths for offline recovery",
            anchor.display()
        )));
    }
    Ok(())
}

/// No Herder connection may let SQLite perform an implicit checkpoint and
/// unlink sidecars on close. The live owner moves the WAL explicitly.
pub(super) fn keep_sidecars(db: &Connection) -> Result<()> {
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    Ok(())
}

#[cfg(unix)]
fn file_id(path: &Path) -> io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    let m = path.symlink_metadata()?;
    if m.is_file() {
        Ok((m.dev(), m.ino()))
    } else {
        Err(io::Error::other("not a regular file"))
    }
}
#[cfg(not(unix))]
fn file_id(_path: &Path) -> io::Result<Identity> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "authority file identity unavailable",
    ))
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Healthy,
    WalUnlinked,
    OtherFile,
}

fn classify(
    main_and_shm_match: bool,
    wal_matches: bool,
    wal_absent: bool,
    anchor_matches: bool,
) -> Change {
    match (main_and_shm_match, wal_matches, wal_absent, anchor_matches) {
        (true, true, _, true) => Change::Healthy,
        (true, false, true, true) => Change::WalUnlinked,
        _ => Change::OtherFile,
    }
}

#[test]
fn only_a_missing_wal_can_be_restored_from_its_original_link() {
    use Change::*;
    assert_eq!(classify(true, true, false, true), Healthy);
    assert_eq!(classify(true, false, true, true), WalUnlinked);
    assert_eq!(classify(true, false, false, true), OtherFile);
    assert_eq!(classify(false, false, true, true), OtherFile);
    assert_eq!(classify(true, false, true, false), OtherFile);
}

pub(super) struct Live {
    path: PathBuf,
    main: Identity,
    shm: Identity,
    wal: Identity,
    anchor: PathBuf,
    incident: AtomicBool,
    epoch: AtomicU64,
    monitor: Mutex<Monitor>,
    _lock: File,
}

struct Monitor {
    db: Connection,
    epoch: u64,
    incident: Option<Incident>,
}

#[derive(Default)]
struct Incident {
    saved: bool,
    warned: bool,
}

impl Live {
    /// Keep a SQLite connection in WAL mode for the owner's lifetime. Its main
    /// database shared lock also prevents an older SQLite client (unaware of
    /// `.writer-lock`) taking the exclusive lock needed for last-close unlink.
    pub(super) fn start(path: &Path, main: Identity) -> Result<Self> {
        let lock = writer_lock(path, true)?;
        let wal_path = sidecar(path, "-wal");
        let anchor = sidecar(path, "-wal.anchor");
        check_saved_wal(path)?;
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        keep_sidecars(&db)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(refusal("authority could not enter WAL mode"));
        }
        // Open the pager and WAL/SHM, without holding a read transaction open.
        db.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
        if identity(path) != Some(main) {
            return Err(Error::InvalidPath(path.into()));
        }
        let shm = file_id(&sidecar(path, "-shm")).map_err(refusal)?;
        let wal = file_id(&wal_path).map_err(refusal)?;
        match fs::hard_link(&wal_path, &anchor) {
            Ok(()) => sync_directory(path).map_err(refusal)?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(refusal(error)),
        }
        let live = Self {
            path: path.into(),
            main,
            shm,
            wal,
            anchor,
            incident: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            monitor: Mutex::new(Monitor {
                db,
                epoch: 0,
                incident: None,
            }),
            _lock: lock,
        };
        live.check()?;
        Ok(live)
    }

    pub(super) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    fn change(&self, wal_path: &Path) -> Change {
        let wal = file_id(wal_path);
        classify(
            identity(&self.path) == Some(self.main)
                && file_id(&sidecar(&self.path, "-shm")).ok() == Some(self.shm),
            wal.as_ref().is_ok_and(|id| *id == self.wal),
            wal.is_err_and(|e| e.kind() == io::ErrorKind::NotFound),
            file_id(&self.anchor).ok() == Some(self.wal),
        )
    }

    /// Check before leasing a connection, and before the mover touches SQLite.
    /// The common path does not take a lock or wait for a checkpoint. Repair a
    /// missing WAL by publishing the *same* inode, not by opening stale bytes
    /// with the old SHM. link(2) never overwrites a concurrently restored file.
    pub(super) fn check(&self) -> Result<()> {
        let wal = sidecar(&self.path, "-wal");
        let change = self.change(&wal);
        if change == Change::Healthy {
            return Ok(());
        }
        self.incident.store(true, Ordering::Release);
        if change == Change::WalUnlinked {
            match fs::hard_link(&self.anchor, &wal) {
                Ok(()) => {
                    // Linux still labels an old descriptor "(deleted)" after
                    // relinking the inode. Open fresh leases on that inode.
                    self.epoch.fetch_add(1, Ordering::AcqRel);
                    sync_directory(&self.path).map_err(refusal)?;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    sync_directory(&self.path).map_err(refusal)?;
                }
                Err(error) => return Err(refusal(error)),
            }
            if self.change(&wal) == Change::Healthy {
                return Ok(());
            }
        }
        Err(refusal(format_args!(
            "authority database or sidecar was replaced at {}; use the saved snapshot for offline recovery",
            self.path.display()
        )))
    }

    pub(super) fn maintain(&self, checkpoint: bool) {
        let healthy = self.check().is_ok();
        let noticed = self.incident.swap(false, Ordering::AcqRel);
        // Real-file tests remove their private directory when finished. Pools
        // normally live until process exit.
        #[cfg(test)]
        if !self.path.parent().is_some_and(Path::is_dir) {
            return;
        }
        let mut monitor = self.monitor.lock().unwrap_or_else(|e| e.into_inner());
        if noticed || !healthy || monitor.incident.is_some() {
            monitor.save_incident(&self.path, healthy);
        }
        let epoch = self.epoch();
        if healthy && epoch != monitor.epoch {
            // Acquire the replacement SQLite shared lock before releasing the
            // old one, so even legacy last-close cleanup stays fenced.
            if let Ok(db) = open_keeper(&self.path)
                && self.check().is_ok()
                && self.epoch() == epoch
            {
                monitor.db = db;
                monitor.epoch = epoch;
            }
        }
        if healthy
            && checkpoint
            && let Err(error) = monitor
                .db
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))
            && self.check().is_ok()
            && !self.incident.load(Ordering::Acquire)
        {
            crate::qlog!("authority operation=checkpoint error={error}");
        }
    }
}

impl Monitor {
    fn save_incident(&mut self, path: &Path, healthy: bool) {
        let incident = self.incident.get_or_insert_with(Default::default);
        if !incident.saved {
            match snapshot(&self.db, path) {
                Ok(saved) => {
                    incident.saved = true;
                    crate::qlog!(
                        "authority files changed: database={} snapshot={} action={}",
                        path.display(),
                        saved.display(),
                        if healthy {
                            "original WAL linked back"
                        } else {
                            "conflicting files left untouched; offline recovery required"
                        }
                    );
                }
                Err(error) if !incident.warned => {
                    incident.warned = true;
                    crate::qlog!(
                        "authority files changed: database={} snapshot pending: {error}",
                        path.display()
                    );
                }
                Err(_) => {}
            }
        }
        if healthy && incident.saved {
            self.incident = None;
        }
    }
}

fn open_keeper(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    keep_sidecars(&db)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
    Ok(db)
}

fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(
        path.parent()
            .ok_or_else(|| io::Error::other("authority has no directory"))?,
    )?
    .sync_all()
}

fn snapshot(db: &Connection, path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| refusal("authority has no directory"))?;
    let file = tempfile::Builder::new()
        .prefix(".authority-rescue-")
        .suffix(".db")
        .tempfile_in(parent)
        .map_err(refusal)?;
    db.backup(rusqlite::MAIN_DB, file.path(), None)?;
    // The rescue file must be usable without any of the original sidecars.
    let saved = Connection::open(file.path())?;
    let mode: String = saved.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err(refusal("authority snapshot is not standalone"));
    }
    saved.close().map_err(|(_, e)| e)?;
    file.as_file().sync_all().map_err(refusal)?;
    let saved = parent.join(
        file.path()
            .file_name()
            .ok_or_else(|| refusal("authority snapshot has no name"))?
            .to_string_lossy()
            .trim_start_matches('.'),
    );
    file.persist_noclobber(&saved).map_err(refusal)?;
    sync_directory(path).map_err(refusal)?;
    Ok(saved)
}
