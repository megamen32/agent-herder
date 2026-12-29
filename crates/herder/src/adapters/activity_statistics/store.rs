//! Sessions already read, by the stamp their own store gave them. Only a changed session is written.
use super::{session::Session, summary::Source};
use rusqlite::{Connection, OptionalExtension, params};
use std::{fs, io, path::Path};

/// A new shape of [`Session`] or a new way to read one takes a new name.
const FILE: &str = "activity-sessions-v1.sqlite";
/// Written together. A restart in the first long pass loses at most this many.
const BATCH: usize = 200;

pub(super) struct Store {
    db: Connection,
    waiting: usize,
}

impl Store {
    pub fn open(cache: &Path) -> io::Result<Self> {
        let path = cache.join(FILE);
        private(&path)?;
        let db = connect(&path).or_else(|_| {
            // Our own copy of what the harnesses keep: a broken one is counted anew.
            fs::remove_file(&path)?;
            private(&path)?;
            connect(&path).map_err(io::Error::other)
        })?;
        Ok(Self { db, waiting: 0 })
    }

    /// The session under this stamp, read by `parse` when it is not known yet.
    pub fn session(&mut self, source: Source, id: &str, stamp: &str, parse: impl FnOnce() -> io::Result<Session>) -> io::Result<Session> {
        let known: Option<String> = self
            .db
            .prepare_cached("SELECT body FROM session WHERE harness=?1 AND id=?2 AND stamp=?3")
            .and_then(|mut query| query.query_row(params![source.name(), id, stamp], |row| row.get(0)).optional())
            .unwrap_or(None);
        if let Some(session) = known.and_then(|body| serde_json::from_str(&body).ok()) {
            return Ok(session);
        }
        let session = parse()?;
        self.keep(source, id, stamp, &session).map_err(io::Error::other)?;
        Ok(session)
    }

    fn keep(&mut self, source: Source, id: &str, stamp: &str, session: &Session) -> rusqlite::Result<()> {
        if self.waiting == 0 {
            self.db.execute_batch("BEGIN")?;
        }
        self.db
            .prepare_cached("INSERT OR REPLACE INTO session(harness,id,stamp,last_ms,body) VALUES(?1,?2,?3,?4,?5)")?
            .execute(params![source.name(), id, stamp, session.last_ms, serde_json::to_string(session).unwrap_or_default()])?;
        self.waiting += 1;
        if self.waiting >= BATCH { self.commit() } else { Ok(()) }
    }

    fn commit(&mut self) -> rusqlite::Result<()> {
        if std::mem::take(&mut self.waiting) > 0 {
            self.db.execute_batch("COMMIT")?;
        }
        Ok(())
    }

    /// The end of a pass: what is too old for any period goes. A failure only leaves the copy larger.
    pub fn forget_before(&mut self, oldest_ms: i64) {
        let _ = self.commit();
        let _ = self.db.execute("DELETE FROM session WHERE last_ms IS NULL OR last_ms<?1", [oldest_ms]);
    }
}

/// The names of the files agents worked on are for the owner of the account only.
/// The journal files of SQLite take the mode of the database.
fn private(path: &Path) -> io::Result<()> {
    let file = fs::File::options().create(true).append(true).open(path)?;
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    #[cfg(not(unix))]
    drop(file);
    Ok(())
}

fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=OFF;
         CREATE TABLE IF NOT EXISTS session(harness TEXT NOT NULL, id TEXT NOT NULL, stamp TEXT NOT NULL,
            last_ms INTEGER, body TEXT NOT NULL, PRIMARY KEY(harness,id)) WITHOUT ROWID;",
    )?;
    Ok(db)
}
