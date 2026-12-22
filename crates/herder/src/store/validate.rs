use super::*;

/// Indexes a store may have without another version: they change no meaning,
/// only the cost of a read. Releases before #930 refuse a store with one, so a
/// rollback past it must drop the index first.
pub(super) const OPTIONAL_INDEXES: &[(&str, &str)] =
    &[("intents_target", INTENTS_TARGET)];
pub(crate) const INTENTS_TARGET: &str = "CREATE INDEX intents_target ON intents(target)";

pub(crate) fn has_intents_target(connection: &Connection) -> Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='intents_target')",
        [],
        |row| row.get(0),
    )
}

/// Device, inode, birth, schema cookie, store version.
type SchemaStamp = (u64, u64, std::time::SystemTime, i64, i32);

impl Writer {
    /// Verify required definitions, including the old fences and the v2
    /// immutability triggers. An integer version alone is not a schema identity.
    pub(super) fn reference_schema(version: i32) -> Result<&'static Reference> {
        // The reference is built from compile-time DDL in memory: it either
        // always succeeds or always fails, so a cached failure is the same
        // failure every open would have reported.
        static V2: std::sync::OnceLock<Reference> = std::sync::OnceLock::new();
        static V3: std::sync::OnceLock<Reference> = std::sync::OnceLock::new();
        static V4: std::sync::OnceLock<Reference> = std::sync::OnceLock::new();
        static V5: std::sync::OnceLock<Reference> = std::sync::OnceLock::new();
        let slot: &'static std::sync::OnceLock<Reference> = match version {
            2 => &V2,
            3 => &V3,
            4 => &V4,
            5 => &V5,
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        // The reference is compile-time DDL built in memory; failing here is a
        // build defect, not a property of the opened file, so it is reported
        // loudly instead of being turned into a per-open "bad store" error.
        Ok(slot.get_or_init(|| Self::build_reference(version).expect("reference schema builds")))
    }

    pub(super) fn build_reference(version: i32) -> Result<Reference> {
        let reference = Self::configure(Connection::open_in_memory()?, WRITER_VERSION)?;
        reference.execute_batch(&format!("BEGIN EXCLUSIVE;\n{SCHEMA}\nCOMMIT;"))?;
        reference.execute_batch(include_str!("migration_v1_v2.sql"))?;
        if version >= 3 {
            reference.execute_batch(include_str!("migration_v2_v3.sql"))?;
        }
        if version >= 4 {
            reference.execute_batch(include_str!("migration_v3_v4.sql"))?;
        }
        if version >= 5 {
            reference.execute_batch(include_str!("migration_v4_v5.sql"))?;
        }
        let mut stmt=reference.prepare("SELECT type,name,sql FROM sqlite_schema WHERE type IN ('table','index','trigger') AND name NOT LIKE 'sqlite_%' ORDER BY type,name")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        let rows = rows.collect::<Result<Vec<_>>>()?;
        let count_sql = "SELECT count(*) FROM sqlite_schema WHERE type IN ('table','index','trigger','view') AND name NOT LIKE 'sqlite_%'";
        let expected: i64 = reference.query_row(count_sql, [], |r| r.get(0))?;
        Ok(Reference { rows, expected })
    }

    pub(super) fn validate_schema(connection: &Connection, version: i32) -> Result<()> {
        use rusqlite::OptionalExtension;
        let reference = Self::reference_schema(version)?;
        for (kind, name, sql) in &reference.rows {
            let actual: Option<Option<String>> = connection
                .query_row(
                    "SELECT sql FROM sqlite_schema WHERE type=?1 AND name=?2",
                    params![kind, name],
                    |r| r.get(0),
                )
                .optional()?;
            if actual != Some(sql.clone()) {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_SCHEMA),
                    Some(format!("v2 store schema mismatch: {kind} {name}")),
                ));
            }
        }
        let count_sql = "SELECT count(*) FROM sqlite_schema WHERE type IN ('table','index','trigger','view') AND name NOT LIKE 'sqlite_%'";
        let actual: i64 = connection.query_row(count_sql, [], |r| r.get(0))?;
        let known = "SELECT count(*) FROM sqlite_schema WHERE type='index' AND name=?1 AND sql=?2";
        let mut allowed = reference.expected;
        for (name, sql) in OPTIONAL_INDEXES {
            allowed += connection.query_row(known, params![name, sql], |r| r.get::<_, i64>(0))?;
        }
        if allowed != actual {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_SCHEMA),
                Some("unexpected v2 schema objects".into()),
            ));
        }
        Ok(())
    }
    /// Check the exact v3 schema on the caller's existing connection. The
    /// caller owns the read transaction and any filesystem identity checks.
    pub fn validate_exact_v3(connection: &Connection) -> Result<()> {
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != 3 {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_SCHEMA),
                Some("scoped authority requires exact schema version 3".into()),
            ));
        }
        Self::validate_schema(connection, 3)
    }
    /// Most questions about a session start from the sends to it.
    pub(crate) fn ensure_intents_target(&self) -> Result<()> {
        if has_intents_target(&self.connection)? {
            return Ok(());
        }
        self.connection.execute_batch(INTENTS_TARGET)
    }
    /// SQLite counts every schema change of a file in `schema_version`. The
    /// file is known by inode and birth, so neither a replaced nor a changed
    /// store is taken for the one that was compared.
    fn schema_stamp(connection: &Connection, version: i32) -> Option<SchemaStamp> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let file = std::fs::metadata(connection.path().filter(|path| !path.is_empty())?).ok()?;
            let cookie = connection.pragma_query_value(None, "schema_version", |row| row.get(0)).ok()?;
            Some((file.dev(), file.ino(), file.created().ok()?, cookie, version))
        }
        #[cfg(not(unix))]
        None
    }
    /// `validate_schema`, skipped for a file whose schema already passed it.
    pub(super) fn validate_schema_once(connection: &Connection, version: i32) -> Result<()> {
        static VALID: std::sync::Mutex<std::collections::BTreeSet<SchemaStamp>> =
            std::sync::Mutex::new(std::collections::BTreeSet::new());
        let valid = || VALID.lock().unwrap_or_else(|error| error.into_inner());
        let stamp = Self::schema_stamp(connection, version);
        if stamp.as_ref().is_some_and(|stamp| valid().contains(stamp)) {
            return Ok(());
        }
        Self::validate_schema(connection, version)?;
        valid().extend(stamp);
        Ok(())
    }
    /// Scoped authority accepts only a complete, validated v3, v4 or v5 store.
    pub fn validate_scoped_schema(connection: &Connection) -> Result<()> {
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if !matches!(version, 3..=5) {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_SCHEMA),
                Some("scoped authority requires schema version 3, 4 or 5".into()),
            ));
        }
        Self::validate_schema_once(connection, version)
    }
}
