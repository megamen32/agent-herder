//! Observe the names around an already open WAL connection. No raw FD is
//! opened on the main file: POSIX close() would drop SQLite's process locks.
use super::{guard::store_io, identity, Identity};
use rusqlite::{config::DbConfig, ffi, Connection, Error, OpenFlags, Result};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Name {
    Same,
    Gone,
    Different,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    None,
    Unlinked,
    Replaced,
}

fn classify(main: Name, wal: Name, shm: Name) -> Change {
    match (main, wal, shm) {
        (Name::Same, Name::Same, Name::Same) => Change::None,
        (Name::Same, Name::Same | Name::Gone, Name::Same | Name::Gone) => Change::Unlinked,
        _ => Change::Replaced,
    }
}

fn name(path: &Path, expected: Identity) -> Name {
    match path.symlink_metadata() {
        Ok(meta) if metadata_identity(&meta) == Some(expected) => Name::Same,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Name::Gone,
        _ => Name::Different,
    }
}

#[cfg(unix)]
pub(super) fn metadata_identity(meta: &fs::Metadata) -> Option<Identity> {
    use std::os::unix::fs::MetadataExt;
    regular_identity(meta.is_file(), meta.nlink(), meta.dev(), meta.ino())
}

#[cfg(unix)]
fn regular_identity(regular: bool, links: u64, device: u64, inode: u64) -> Option<Identity> {
    (regular && links == 1).then_some((device, inode))
}

#[cfg(not(unix))]
pub(super) fn metadata_identity(_: &fs::Metadata) -> Option<Identity> {
    None
}

pub(super) fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

#[derive(Clone, Debug)]
pub(super) struct Files {
    main: Identity,
    wal: (PathBuf, Identity),
    shm: (PathBuf, Identity),
}

impl Files {
    fn capture(path: &Path, main: Identity) -> Result<Self> {
        let wal = sidecar(path, "-wal");
        let shm = sidecar(path, "-shm");
        let stamp = |p: &Path| identity(p).ok_or_else(|| Error::InvalidPath(p.into()));
        if stamp(path)? != main {
            return Err(Error::InvalidPath(path.into()));
        }
        Ok(Self {
            main,
            wal: (wal.clone(), stamp(&wal)?),
            shm: (shm.clone(), stamp(&shm)?),
        })
    }

    pub(super) fn change(&self, path: &Path) -> Change {
        classify(
            name(path, self.main),
            name(&self.wal.0, self.wal.1),
            name(&self.shm.0, self.shm.1),
        )
    }
}

/// A reusable connection already attached to this WAL, never a connection
/// opened by name once the files are known to be detached.
pub(super) fn open(path: &Path, main: Identity) -> Result<Option<(Connection, Files)>> {
    if identity(path) != Some(main) {
        return Err(Error::InvalidPath(path.into()));
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    keep_wal(&db)?;
    db.busy_timeout(std::time::Duration::ZERO)?;
    db.pragma_update(None, "synchronous", "FULL")?;
    let mode: String = db.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Ok(None);
    }
    // Read a page, not simply the configured journal mode: SQLite opens the
    // WAL and maps the SHM on its first pager read.
    db.pragma_query_value(None, "schema_version", |r| r.get::<_, i32>(0))?;
    let files = Files::capture(path, main)?;
    Ok(Some((db, files)))
}

/// Close cannot checkpoint or unlink by name, including when another inode
/// has since appeared there. All scheduled checkpoints use the pinned handle.
pub(super) fn keep_wal(db: &Connection) -> Result<()> {
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    Ok(())
}

pub(super) fn rescue(source: &Connection, path: &Path) -> Result<PathBuf> {
    use rusqlite::backup::{Backup, StepResult};
    let parent = path
        .parent()
        .ok_or_else(|| Error::InvalidPath(path.into()))?;
    let dir = tempfile::Builder::new()
        .prefix("authority-rescue-")
        .tempdir_in(parent)
        .map_err(store_io)?;
    let target = dir.path().join("state.db");
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    drop(options.open(&target).map_err(store_io)?);
    let mut copy = Connection::open_with_flags(&target, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    match Backup::new(source, &mut copy)?.step(-1)? {
        StepResult::Done => {}
        _ => return Err(super::busy()),
    }
    let mode: String = copy.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    let check: String = copy.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("delete") || check != "ok" {
        return Err(Error::SqliteFailure(
            ffi::Error::new(ffi::SQLITE_CORRUPT),
            Some("authority rescue did not produce a standalone, valid database".into()),
        ));
    }
    copy.close().map_err(|(_, e)| e)?;
    // These are the new snapshot and its directory, not open authority files.
    File::open(&target)
        .and_then(|f| f.sync_all())
        .map_err(store_io)?;
    File::open(dir.path())
        .and_then(|f| f.sync_all())
        .map_err(store_io)?;
    File::open(parent)
        .and_then(|f| f.sync_all())
        .map_err(store_io)?;
    Ok(dir.keep().join("state.db"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_sidecar_of_the_same_main_is_safe_to_checkpoint() {
        use Change::*;
        use Name::*;
        for (main, wal, shm, want) in [
            (Same, Same, Same, None),
            (Same, Gone, Same, Unlinked),
            (Same, Gone, Gone, Unlinked),
            (Same, Same, Gone, Unlinked),
            (Same, Different, Same, Replaced),
            (Same, Gone, Different, Replaced),
            (Gone, Same, Same, Replaced),
            (Different, Gone, Gone, Replaced),
        ] {
            assert_eq!(classify(main, wal, shm), want);
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_regular_file_with_one_link_is_a_tracked_identity() {
        assert_eq!(regular_identity(true, 1, 7, 9), Some((7, 9)));
        assert_eq!(regular_identity(true, 0, 7, 9), None);
        assert_eq!(regular_identity(true, 2, 7, 9), None);
        assert_eq!(regular_identity(false, 1, 7, 9), None);
    }

    #[test]
    fn sidecar_is_added_to_the_full_filename() {
        assert_eq!(
            sidecar(Path::new("/a/state.db"), "-wal"),
            Path::new("/a/state.db-wal")
        );
    }
}
