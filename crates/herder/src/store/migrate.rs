use super::*;

/// What the file system says about a store that is about to be migrated.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy)]
struct StoreFile {
    beside_gate: bool,
    regular: bool,
    links: u64,
    owned: bool,
    mode: u32,
}

/// Pure: why this file must not be migrated, or `None`. The directory may be
/// reached through a symlink, as the gate lock allows; the file itself may not.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn location_refusal(file: StoreFile) -> Option<&'static str> {
    if !file.beside_gate {
        Some("the store is not in the directory of its gate")
    } else if !file.regular {
        Some("the store is not a regular file")
    } else if file.links != 1 {
        Some("the store has other hard links")
    } else if !file.owned {
        Some("the store and its gate have different owners")
    } else if file.mode & 0o077 != 0 {
        Some("the store is accessible to other users")
    } else {
        None
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn refused(reason: impl std::fmt::Display) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
        Some(format!("migration refused: {reason}")),
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
type FileId = (i64, i64);

impl Writer {
    /// Device and inode of the gate and of the store, after the location check.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn migration_identity(
        connection: &Connection,
        gate: &crate::application::target_gate::PinnedTargetGateGuard,
    ) -> Result<(FileId, FileId)> {
        use std::os::unix::fs::MetadataExt;
        let id = |(dev, ino): (u64, u64)| -> Result<FileId> {
            Ok((i64::try_from(dev).map_err(refused)?, i64::try_from(ino).map_err(refused)?))
        };
        let database: String =
            connection.query_row("SELECT file FROM pragma_database_list WHERE name='main'", [], |r| r.get(0))?;
        let path = Path::new(&database);
        let meta = std::fs::symlink_metadata(path).map_err(refused)?;
        let directory = path.parent().ok_or_else(|| refused("the store has no directory"))?;
        let file = StoreFile {
            beside_gate: path.is_absolute()
                && directory.canonicalize().map_err(refused)? == gate.directory().canonicalize().map_err(refused)?,
            regular: meta.is_file(),
            links: meta.nlink(),
            owned: meta.uid() == gate.owner().map_err(refused)?,
            mode: meta.mode(),
        };
        match location_refusal(file) {
            Some(reason) => Err(refused(reason)),
            None => Ok((id(gate.identity().map_err(refused)?)?, id((meta.dev(), meta.ino()))?)),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn migration_bound(connection: &Connection, gate: FileId, store: FileId) -> Result<bool> {
        connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM humanstop_authority WHERE singleton=1 \
             AND gate_device=?1 AND gate_inode=?2 AND database_device=?3 AND database_inode=?4)",
            params![gate.0, gate.1, store.0, store.1],
            |r| r.get(0),
        )
    }

    /// Migrate a validated v3 store atomically. The old writer is consumed;
    /// callers must reopen to obtain the v4 writer fence. Never called by open.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn migrate_search_v4(
        mut self,
        gate: &crate::application::target_gate::PinnedTargetGateGuard,
    ) -> Result<()> {
        use rusqlite::TransactionBehavior;
        let (gate_id, store_id) = Self::migration_identity(&self.connection, gate)?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)?;
        let version: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != 3 {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_SCHEMA),
                Some("search migration requires exact v3".into()),
            ));
        }
        Self::validate_schema(&tx, 3)?;
        let bound = Self::migration_bound(&tx, gate_id, store_id)?;
        if !bound {
            return Err(refused("the store is bound to another gate or database file"));
        }
        tx.execute_batch(include_str!("migration_v3_v4.sql"))?;
        tx.commit()
    }
    /// Upgrade the existing v4 corpus atomically under its pinned authority
    /// gate. This consumes the old writer; reopen for the v5 fence. Ordinary
    /// reads and writer opens never call this migration.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn migrate_search_v5(
        mut self,
        gate: &crate::application::target_gate::PinnedTargetGateGuard,
    ) -> Result<()> {
        use rusqlite::TransactionBehavior;
        let (gate_id, store_id) = Self::migration_identity(&self.connection, gate)?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)?;
        let valid_writer: bool = tx.query_row(
            "SELECT (SELECT user_version FROM pragma_user_version)=4 AND herder_writer_version()=4",
            [],
            |r| r.get(0),
        )?;
        if !valid_writer {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_SCHEMA),
                Some("message search migration requires exact v4 writer".into()),
            ));
        }
        Self::validate_schema(&tx, 4)?;
        let bound = Self::migration_bound(&tx, gate_id, store_id)?;
        if !bound {
            return Err(refused("the store is bound to another gate or database file"));
        }
        tx.execute_batch(include_str!("migration_v4_v5.sql"))?;
        tx.commit()
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn a_store_file_is_refused_with_the_first_reason_that_applies() {
        let good = StoreFile { beside_gate: true, regular: true, links: 1, owned: true, mode: 0o100600 };
        assert_eq!(location_refusal(good), None);
        for (file, reason) in [
            (StoreFile { beside_gate: false, links: 2, ..good }, "directory of its gate"),
            (StoreFile { regular: false, ..good }, "regular file"),
            (StoreFile { links: 2, ..good }, "hard links"),
            (StoreFile { owned: false, ..good }, "owners"),
            (StoreFile { mode: 0o100640, ..good }, "other users"),
        ] {
            assert!(location_refusal(file).unwrap().contains(reason));
        }
    }
}
