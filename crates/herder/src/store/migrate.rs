use super::*;

impl Writer {
    /// Migrate a validated v3 store atomically. The old writer is consumed;
    /// callers must reopen to obtain the v4 writer fence. Never called by open.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn migrate_search_v4(
        mut self,
        gate: &crate::application::target_gate::PinnedTargetGateGuard,
    ) -> Result<()> {
        use rusqlite::TransactionBehavior;
        use std::os::unix::fs::MetadataExt;
        let database: String = self.connection.query_row(
            "SELECT file FROM pragma_database_list WHERE name='main'",
            [],
            |r| r.get(0),
        )?;
        let path = std::path::Path::new(&database);
        let meta = std::fs::symlink_metadata(path).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let (dev, ino) = gate.identity().map_err(|_| rusqlite::Error::InvalidQuery)?;
        if !path.is_absolute()
            || path.parent() != Some(gate.directory())
            || path.canonicalize().ok().as_deref() != Some(path)
            || !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != gate.owner().map_err(|_| rusqlite::Error::InvalidQuery)?
            || meta.mode() & 0o077 != 0
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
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
        let bound: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_authority WHERE singleton=1 AND gate_device=?1 AND gate_inode=?2 AND database_device=?3 AND database_inode=?4)", params![i64::try_from(dev).map_err(|_| rusqlite::Error::InvalidQuery)?, i64::try_from(ino).map_err(|_| rusqlite::Error::InvalidQuery)?, i64::try_from(meta.dev()).map_err(|_| rusqlite::Error::InvalidQuery)?, i64::try_from(meta.ino()).map_err(|_| rusqlite::Error::InvalidQuery)?], |r| r.get(0))?;
        if !bound {
            return Err(rusqlite::Error::InvalidQuery);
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
        use std::os::unix::fs::MetadataExt;
        let database: String = self.connection.query_row(
            "SELECT file FROM pragma_database_list WHERE name='main'",
            [],
            |r| r.get(0),
        )?;
        let path = Path::new(&database);
        let meta = std::fs::symlink_metadata(path).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let (dev, ino) = gate.identity().map_err(|_| rusqlite::Error::InvalidQuery)?;
        if !path.is_absolute()
            || path.parent() != Some(gate.directory())
            || path.canonicalize().ok().as_deref() != Some(path)
            || !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != gate.owner().map_err(|_| rusqlite::Error::InvalidQuery)?
            || meta.mode() & 0o077 != 0
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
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
        let bound: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM humanstop_authority WHERE singleton=1 \
             AND gate_device=?1 AND gate_inode=?2 AND database_device=?3 AND database_inode=?4)",
            params![
                i64::try_from(dev).map_err(|_| rusqlite::Error::InvalidQuery)?,
                i64::try_from(ino).map_err(|_| rusqlite::Error::InvalidQuery)?,
                i64::try_from(meta.dev()).map_err(|_| rusqlite::Error::InvalidQuery)?,
                i64::try_from(meta.ino()).map_err(|_| rusqlite::Error::InvalidQuery)?,
            ],
            |r| r.get(0),
        )?;
        if !bound {
            return Err(rusqlite::Error::InvalidQuery);
        }
        tx.execute_batch(include_str!("migration_v4_v5.sql"))?;
        tx.commit()
    }
}
