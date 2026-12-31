//! Moving the write-ahead log into the database syncs both files. By default the
//! writer whose commit fills the log does it, and on a saturated disk everyone
//! queued for the one writer waits with it. Here a thread of its own does it.
use super::POOLS;
use crate::application::log_queue;
use rusqlite::{hooks::Wal, Connection, Result};
use std::{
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

/// From now on a commit of `db` only asks for the move, and makes it itself
/// only when there is no thread to ask.
pub(super) fn defer(db: &Connection) {
    db.wal_hook(Some(|wal: &Wal, pages| {
        if full(pages) && !ask() {
            wal.checkpoint()
        } else {
            Ok(())
        }
    }));
}

static MOVER: Mutex<Option<mpsc::SyncSender<()>>> = Mutex::new(None);

pub(super) fn monitor() -> Result<()> {
    let mut mover = MOVER.lock().unwrap_or_else(|e| e.into_inner());
    if mover.is_none() {
        *mover = Some(start().map_err(|error| {
            super::files::failure(rusqlite::ffi::SQLITE_IOERR, error.to_string())
        })?);
    }
    Ok(())
}

fn ask() -> bool {
    let mut mover = MOVER.lock().unwrap_or_else(|e| e.into_inner());
    match mover.as_ref().map(|tx| tx.try_send(())) {
        Some(Ok(()) | Err(mpsc::TrySendError::Full(()))) => true,
        Some(Err(mpsc::TrySendError::Disconnected(()))) | None => {
            *mover = None;
            false
        }
    }
}

fn start() -> std::io::Result<mpsc::SyncSender<()>> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("wal-mover".into())
        .spawn(move || {
            loop {
                let checkpoint_requested = match rx.recv_timeout(Duration::from_secs(1)) {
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
                    let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
                    if pool.check_files(&mut state, false).is_err() || !checkpoint_requested {
                        continue;
                    }
                    let keeper = pool.maintenance.lock().unwrap_or_else(|e| e.into_inner());
                    drop(state);
                    // Never reopen state.db by pathname after the identity check.
                    if let Some(db) = keeper.as_ref() {
                        let _ = checkpoint(db).inspect_err(|error| report(error));
                    }
                }
            }
        })?;
    Ok(tx)
}

fn report(error: &dyn std::fmt::Display) {
    log_queue::line(format!("authority operation=checkpoint error={error}"));
}

/// `PASSIVE` waits for nobody and keeps nobody waiting: what a reader still
/// needs is moved next time.
fn checkpoint(db: &Connection) -> Result<()> {
    db.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))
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
