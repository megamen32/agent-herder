//! Moving the write-ahead log into the database syncs both files. By default the
//! writer whose commit fills the log does it, and on a saturated disk everyone
//! queued for the one writer waits with it. Here a thread of its own does it.
use super::POOLS;
use rusqlite::{Connection, OpenFlags, Result, hooks::Wal};
use std::sync::{Once, OnceLock, mpsc};

/// SQLite's own default threshold.
const PAGES: i32 = 1000;

fn full(pages: i32) -> bool {
    pages >= PAGES
}

#[test]
fn a_log_is_full_from_the_threshold_on() {
    for (pages, expected) in [(0, false), (PAGES - 1, false), (PAGES, true), (PAGES + 1, true)] {
        assert_eq!(full(pages), expected, "{pages}");
    }
}

/// From now on a commit of `db` only asks for the move.
pub(super) fn defer(db: &Connection) {
    db.wal_hook(Some(|_: &Wal, pages| -> Result<()> {
        if full(pages) {
            // Full means that a move is already asked for.
            let _ = mover().try_send(());
        }
        Ok(())
    }));
}

fn mover() -> &'static mpsc::SyncSender<()> {
    static MOVER: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
    MOVER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new().name("wal-mover".into()).spawn(move || {
            for () in rx {
                let paths: Vec<_> = POOLS.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect();
                for path in paths.iter().filter(|path| path.exists()) {
                    if let Err(error) = checkpoint(path) {
                        static ONCE: Once = Once::new();
                        ONCE.call_once(|| crate::application::log_queue::line(format!("authority operation=checkpoint error={error}")));
                    }
                }
            }
        });
        if let Err(error) = spawned {
            crate::application::log_queue::line(format!("authority operation=checkpoint error={error}"));
        }
        tx
    })
}

/// `PASSIVE` waits for nobody and keeps nobody waiting: what a reader still
/// needs is moved next time.
fn checkpoint(path: &std::path::Path) -> Result<()> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(path, flags)?.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))
}
