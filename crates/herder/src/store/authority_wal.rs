//! Moving the write-ahead log into the database syncs both files. By default the
//! writer whose commit fills the log does it, and on a saturated disk everyone
//! queued for the one writer waits with it. Here a thread of its own does it.
use super::POOLS;
use rusqlite::{hooks::Wal, Connection, Result};
use std::{
    sync::{mpsc, Mutex},
    time::Duration,
};

static MOVER: Mutex<Option<mpsc::SyncSender<()>>> = Mutex::new(None);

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

/// A commit of `db` only asks for the move. Never checkpoint an unchecked
/// pathname from the committing connection, including on thread-start failure.
pub(super) fn defer(db: &Connection) {
    db.wal_hook(Some(|_: &Wal, pages| {
        if full(pages) {
            if let Some(tx) = MOVER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                let _ = tx.try_send(());
            }
        }
        Ok(())
    }));
}

pub(super) fn ensure_started() -> Result<()> {
    let mut mover = MOVER.lock().unwrap_or_else(|e| e.into_inner());
    if mover.is_none() {
        *mover = Some(start().map_err(super::files::refusal)?);
    }
    Ok(())
}

fn start() -> std::io::Result<mpsc::SyncSender<()>> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("wal-mover".into())
        .spawn(move || loop {
            let checkpoint = match rx.recv_timeout(Duration::from_secs(2)) {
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
                if let Some(live) = &pool.live {
                    live.maintain(checkpoint);
                    pool.discard_relinked();
                }
            }
        })?;
    Ok(tx)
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

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "authority_wal_tests.rs"]
mod tests;
