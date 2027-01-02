//! Move WAL pages on a separate thread, never holding the application writer
//! while an ordinary checkpoint waits for disk. The mover owns an already
//! attached connection: a pathname lookup after detachment is not a recovery.
use super::{
    files::{self, Change, Files},
    Identity, Pool, Role, Sqlite, Wait, POOLS,
};
use crate::application::log_queue;
use rusqlite::{ffi, hooks::Wal, Connection, Error, Result};
use std::{
    path::{Path, PathBuf},
    sync::{mpsc, Mutex},
    time::Duration,
};

/// Four times SQLite's default (16 MiB): the first write after a move syncs the
/// new log's header while it holds the writer, whatever its durability.
pub(in crate::store) const PAGES: i32 = 4000;

fn full(pages: i32) -> bool {
    pages >= PAGES
}

#[test]
fn a_log_is_full_from_the_threshold_on() {
    for (pages, expected) in [
        (0, false),
        (PAGES - 1, false),
        (PAGES, true),
        (PAGES + 1, true),
    ] {
        assert_eq!(full(pages), expected, "{pages}");
    }
}

pub(super) fn defer(db: &Connection) {
    db.wal_hook(Some(|wal: &Wal, pages| {
        if full(pages) && !mover(true) {
            wal.checkpoint()
        } else {
            Ok(())
        }
    }));
}

pub(super) fn watch() {
    mover(false);
}

fn mover(kick: bool) -> bool {
    static MOVER: Mutex<Option<mpsc::SyncSender<()>>> = Mutex::new(None);
    let mut mover = MOVER.lock().unwrap_or_else(|e| e.into_inner());
    if mover.is_none() {
        *mover = start().inspect_err(|error| report(error)).ok();
    }
    let Some(tx) = mover.as_ref() else {
        return false;
    };
    if !kick {
        return true;
    }
    match tx.try_send(()) {
        Ok(()) | Err(mpsc::TrySendError::Full(())) => true,
        Err(mpsc::TrySendError::Disconnected(())) => {
            *mover = None;
            false
        }
    }
}

fn start() -> std::io::Result<mpsc::SyncSender<()>> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("wal-mover".into())
        .spawn(move || loop {
            let move_pages = match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(()) => true,
                Err(mpsc::RecvTimeoutError::Timeout) => false,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            let pools: Vec<_> = POOLS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .cloned()
                .collect();
            for pool in pools {
                if pool.wal.ready(&pool.path) {
                    if move_pages {
                        pool.wal.checkpoint(&pool.path);
                    }
                } else if pool.wal.can_repair()
                    && let Ok(_writer) =
                        Sqlite(Some(pool.clone())).reserve(Role::Writer, Wait::Try, false)
                {
                    let _ = pool.wal.repair(&pool);
                }
            }
        })?;
    Ok(tx)
}

fn report(error: &dyn std::fmt::Display) {
    log_queue::line(format!("authority operation=checkpoint error={error}"));
}

enum Health {
    Rollback,
    Attached(Files),
    Repairing,
    Stopped(PathBuf),
}

struct Attachment {
    db: Connection,
    names: Files,
    saved: Option<PathBuf>,
    warned: bool,
}

impl Attachment {
    fn new(db: Connection, names: Files) -> Self {
        Self {
            db,
            names,
            saved: None,
            warned: false,
        }
    }

    fn save(&mut self, path: &Path) -> Result<()> {
        if self.saved.is_none() {
            match files::rescue(&self.db, path) {
                Ok(saved) => {
                    log_queue::line(format!(
                        "authority: open database files no longer match {}; saved a recovery database at {}",
                        path.display(), saved.display()
                    ));
                    self.saved = Some(saved);
                }
                Err(error) => {
                    if !self.warned {
                        self.warned = true;
                        log_queue::line(format!(
                            "authority: files detached at {}; cannot save them yet ({error}); keeping the original handles",
                            path.display()
                        ));
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }
}

pub(super) struct Monitor {
    health: Mutex<Health>,
    // Only the mover and the exceptional recovery path touch this connection.
    // The usual read/write admission does not take this mutex.
    attached: Mutex<Option<Attachment>>,
}

impl Monitor {
    pub(super) fn open(path: &Path, file: Identity) -> Result<Self> {
        let Some((db, names)) = files::open(path, file)? else {
            return Ok(Self::unwatched());
        };
        Ok(Self {
            health: Mutex::new(Health::Attached(names.clone())),
            attached: Mutex::new(Some(Attachment::new(db, names))),
        })
    }

    pub(super) fn unwatched() -> Self {
        Self {
            health: Mutex::new(Health::Rollback),
            attached: Mutex::new(None),
        }
    }

    pub(super) fn ready(&self, path: &Path) -> bool {
        let mut health = self.health.lock().unwrap_or_else(|e| e.into_inner());
        match &*health {
            Health::Rollback => true,
            Health::Attached(names) if names.change(path) == Change::None => true,
            Health::Attached(_) => {
                *health = Health::Repairing;
                false
            }
            Health::Repairing | Health::Stopped(_) => false,
        }
    }

    fn can_repair(&self) -> bool {
        matches!(
            *self.health.lock().unwrap_or_else(|e| e.into_inner()),
            Health::Repairing
        )
    }

    pub(super) fn unavailable(&self) -> Error {
        let health = self.health.lock().unwrap_or_else(|e| e.into_inner());
        let message = match &*health {
            Health::Stopped(copy) => format!(
                "authority could not safely reopen; a recovery database is at {}; reconcile the files before restarting",
                copy.display()
            ),
            _ => "authority files were detached; recovery is in progress, retry shortly".into(),
        };
        Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_BUSY), Some(message))
    }

    fn checkpoint(&self, path: &Path) {
        let Ok(held) = self.attached.try_lock() else {
            return;
        };
        let Some(attached) = held.as_ref() else {
            return;
        };
        if self.ready(path) {
            let result = attached
                .db
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
            if let Err(error) = result
                && self.ready(path)
            {
                report(&error);
            }
        }
    }

    /// The caller holds the pool's one writer slot and has returned its
    /// SQLite connection. Never attach a second copy of a detached database.
    pub(super) fn repair(&self, pool: &Pool) -> Result<()> {
        let mut held = self.attached.try_lock().map_err(|_| self.unavailable())?;
        let attached = held.as_mut().ok_or_else(|| self.unavailable())?;
        attached.save(&pool.path)?;
        if !pool.close_idle() {
            return Err(self.unavailable());
        }
        let change = attached.names.change(&pool.path);
        if change != Change::Replaced {
            // The original main is still the authoritative inode (the scope
            // row itself pins it). Only the already open handle can checkpoint
            // frames from the detached WAL into it. No path is overwritten.
            let (busy, log, done): (i64, i64, i64) =
                attached
                    .db
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })?;
            if !complete(busy, log, done) {
                return Err(self.unavailable());
            }
        }
        let saved = attached.saved.take().expect("detachment already saved");
        *held = None; // Close the old WAL and SHM before any new attachment.
        let mut health = self.health.lock().unwrap_or_else(|e| e.into_inner());
        if change != Change::Replaced
            && let Ok(Some((db, names))) = files::open(&pool.path, pool.file)
        {
            *health = Health::Attached(names.clone());
            *held = Some(Attachment::new(db, names));
            return Ok(());
        }
        // Neither restore over a replacement inode nor open it for writes.
        *health = Health::Stopped(saved);
        drop(health);
        Err(self.unavailable())
    }
}

fn complete(busy: i64, log: i64, done: i64) -> bool {
    busy == 0 && log >= 0 && log == done
}

#[test]
fn only_a_complete_checkpoint_allows_reopening() {
    for (busy, log, done, expected) in [
        (0, 0, 0, true),
        (0, 1, 1, true),
        (0, -1, -1, false),
        (1, 3, 3, false),
        (0, 3, 2, false),
    ] {
        assert_eq!(complete(busy, log, done), expected);
    }
}

/// A second connection moves the log while the writer commits. SQLite before
/// 3.51.3 can lose a commit then: https://sqlite.org/wal.html#walresetbug
#[test]
fn the_bundled_sqlite_has_the_wal_reset_fix() {
    assert!(
        rusqlite::version_number() >= 3_051_003,
        "{}",
        rusqlite::version()
    );
}
