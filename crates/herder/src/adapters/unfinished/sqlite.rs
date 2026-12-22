//! The shared read-only SQLite edge of the unfinished work readers.
use crate::domain::unfinished::{Evidence, Todo, join};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{path::Path, time::Duration};

pub(super) const UNREADABLE: &str = "store_unreadable";
const BUSY: Duration = Duration::from_millis(500);

pub(super) fn unreadable<E>(_: E) -> &'static str {
    UNREADABLE
}

/// The store, or nothing when the harness never created it.
pub(super) fn open(path: &Path) -> Result<Option<Connection>, &'static str> {
    if !path.try_exists().map_err(unreadable)? {
        return Ok(None);
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(unreadable)?;
    db.busy_timeout(BUSY).map_err(unreadable)?;
    Ok(Some(db))
}

pub(super) fn has_table(db: &Connection, name: &str) -> Result<bool, &'static str> {
    db.query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1", [name], |_| Ok(()))
        .optional()
        .map(|found| found.is_some())
        .map_err(unreadable)
}

/// The items of the root sessions that still have an open one. The `session` and `todo`
/// tables have the same columns in every harness that grew from OpenCode.
pub(super) fn todos(db: &Connection) -> Result<Vec<Evidence>, &'static str> {
    if !has_table(db, "todo")? || !has_table(db, "session")? {
        return Ok(vec![]);
    }
    let mut statement = db
        .prepare(
            "SELECT s.id, s.title, s.directory, max(s.time_updated, t.time_updated), t.content, t.status
             FROM todo t JOIN session s ON s.id = t.session_id
             WHERE s.parent_id IS NULL AND s.time_archived IS NULL AND t.session_id IN
               (SELECT session_id FROM todo WHERE status IN ('pending', 'in_progress'))
             ORDER BY t.session_id, t.position",
        )
        .map_err(unreadable)?;
    let rows = statement
        .query_map([], |r| {
            Ok(Evidence {
                id: r.get(0)?,
                title: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                cwd: r.get(2)?,
                moved_at_ms: r.get(3)?,
                goal: None,
                todos: vec![Todo { text: r.get(4)?, status: r.get(5)? }],
            })
        })
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        .map_err(unreadable)?;
    Ok(join(rows))
}
