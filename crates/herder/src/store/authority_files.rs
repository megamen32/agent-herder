//! Process ownership and recovery of a WAL whose name was removed or replaced.
use super::{identity, Identity, Pool, State};
use crate::application::log_queue;
use rusqlite::{
    backup::{Backup, StepResult},
    config::DbConfig,
    ffi, Connection, Error, OpenFlags, Result,
};
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};

pub(super) fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
}

pub(super) fn failure(code: i32, message: impl Into<String>) -> Error {
    Error::SqliteFailure(ffi::Error::new(code), Some(message.into()))
}

pub(super) fn io(error: std::io::Error) -> Error {
    failure(ffi::SQLITE_IOERR, error.to_string())
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Files {
    db: Option<Identity>,
    wal: Option<Identity>,
    shm: Option<Identity>,
}

impl Files {
    pub(super) fn read(path: &Path) -> Self {
        Self {
            db: identity(path),
            wal: identity(&beside(path, "-wal")),
            shm: identity(&beside(path, "-shm")),
        }
    }

    pub(super) fn complete(self) -> bool {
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
    let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(failure(
            ffi::SQLITE_CANTOPEN,
            "Cannot enable WAL for the authority.",
        ));
    }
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

#[derive(Debug, PartialEq, Eq)]
enum Check {
    Current,
    Wait,
    Save,
    Recover,
    Blocked,
}

fn check(
    expected: Option<Files>,
    current: Files,
    active: bool,
    has_snapshot: bool,
) -> Check {
    match expected {
        None => Check::Blocked,
        Some(expected) if expected == current && !has_snapshot => Check::Current,
        Some(_) if active => Check::Wait,
        Some(_) if has_snapshot => Check::Recover,
        Some(_) => Check::Save,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Checkpoint {
    Done,
    Busy,
    Unsafe,
}

#[derive(Debug, PartialEq, Eq)]
enum Recovery {
    Reopen,
    Retry,
    Reconcile,
}

fn recovery(checkpoint: Checkpoint, still_missing: bool) -> Recovery {
    match (checkpoint, still_missing) {
        (Checkpoint::Done, true) => Recovery::Reopen,
        (Checkpoint::Busy, true) => Recovery::Retry,
        _ => Recovery::Reconcile,
    }
}

fn checkpoint(source: &Connection) -> Checkpoint {
    match source.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i32>(0)) {
        Ok(0) => Checkpoint::Done,
        Ok(_) => Checkpoint::Busy,
        Err(error) if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => {
            Checkpoint::Busy
        }
        Err(_) => Checkpoint::Unsafe,
    }
}

fn wal_missing(path: &Path, expected: Files) -> bool {
    expected.only_wal_missing(Files::read(path))
        && matches!(
            beside(path, "-wal").symlink_metadata(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        )
}

fn blocked() -> Error {
    failure(
        ffi::SQLITE_CANTOPEN,
        "Authority files changed; reconcile the logged rescue before restarting.",
    )
}

impl Pool {
    /// Called with pool admission closed. All active leases must have finished
    /// (apart from the writer slot that is opening or returning its connection).
    pub(super) fn check_files(&self, state: &mut State, owns_writer_slot: bool) -> Result<()> {
        let active = state.readers.active != 0
            || state.writer.active > usize::from(owns_writer_slot);
        let action = check(
            state.files,
            Files::read(&self.path),
            active,
            state.recovery_snapshot.is_some(),
        );
        let save = match action {
            Check::Current => return Ok(()),
            Check::Wait => return Err(super::busy()),
            Check::Blocked => return Err(blocked()),
            Check::Save => true,
            Check::Recover => false,
        };

        // Drain independent SQLite clients too, before closing the original
        // descriptors or recreating a sidecar.
        let _recovery = super::clients::recovery_lock(&self.path)?;
        let mut maintenance = self.maintenance.lock().unwrap_or_else(|e| e.into_inner());
        let Some(source) = maintenance.as_ref() else {
            return Err(failure(
                ffi::SQLITE_CANTOPEN,
                "Authority recovery needs its original SQLite connection.",
            ));
        };
        if save {
            state.recovery_snapshot = Some(self.save_rescue(state, source)?);
        }

        // Do not copy raw pages or replace the pinned state.db inode. If a
        // short read transaction blocks SQLite, keep the old connection and
        // the one saved copy. The WAL monitor will retry without a new write.
        let expected = state.files.expect("recovery requires pinned files");
        let attempt = if wal_missing(&self.path, expected) {
            checkpoint(source)
        } else {
            Checkpoint::Unsafe
        };
        let resume = match recovery(attempt, wal_missing(&self.path, expected)) {
            Recovery::Retry => return Err(super::busy()),
            Recovery::Reopen => true,
            Recovery::Reconcile => false,
        };

        state.files = None;
        state.readers.idle.clear();
        state.writer.idle.clear();
        let saved = state.recovery_snapshot.take().expect("rescue saved");
        let resumed = if resume {
            drop(maintenance.take());
            keeper(&self.path, self.file).and_then(|(connection, files)| {
                *maintenance = Some(connection);
                if let Some(owner) = &self.owner {
                    owner.publish(files)?;
                }
                state.files = Some(files);
                state.recovery_warned = false;
                Ok(())
            })
        } else {
            Err(failure(
                ffi::SQLITE_CANTOPEN,
                "Authority changed; automatic repair could not safely checkpoint the original WAL.",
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

    fn save_rescue(&self, state: &mut State, source: &Connection) -> Result<PathBuf> {
        snapshot(&self.path, source).inspect_err(|error| {
            if !state.recovery_warned {
                state.recovery_warned = true;
                log_queue::line(format!(
                    "authority operation=rescue path={} error={error}; keeping original files open",
                    self.path.display()
                ));
            }
        })
    }
}

#[test]
fn choose_recovery_from_the_observed_files_and_leases() {
    let pinned = Files {
        db: Some((1, 2)),
        wal: Some((1, 3)),
        shm: Some((1, 4)),
    };
    let detached = Files { wal: None, ..pinned };
    for (expected, observed, active, saved, action) in [
        (None, pinned, false, false, Check::Blocked),
        (Some(pinned), pinned, true, false, Check::Current),
        (Some(pinned), detached, true, false, Check::Wait),
        (Some(pinned), detached, false, false, Check::Save),
        (Some(pinned), detached, true, true, Check::Wait),
        (Some(pinned), detached, false, true, Check::Recover),
        (Some(pinned), pinned, false, true, Check::Recover),
    ] {
        assert_eq!(check(expected, observed, active, saved), action);
    }
}

#[test]
fn only_retry_busy_while_the_wal_is_still_the_only_missing_file() {
    use Checkpoint::*;
    for (result, missing, action) in [
        (Done, true, Recovery::Reopen),
        (Busy, true, Recovery::Retry),
        (Unsafe, true, Recovery::Reconcile),
        (Done, false, Recovery::Reconcile),
        (Busy, false, Recovery::Reconcile),
        (Unsafe, false, Recovery::Reconcile),
    ] {
        assert_eq!(recovery(result, missing), action);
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
        Some(files) if files == Files::read(&pool.path) && state.recovery_snapshot.is_none() => {
            Ok(())
        }
        Some(_) => Err(super::busy()),
        None => Err(blocked()),
    }
}
