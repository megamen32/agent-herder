//! Exact stop-authority identity values. The deployed Unix schema uses the legacy columns;
//! the Windows representation is reserved for the separately reviewed v6 migration.
//! No path, ACL or native handle validation is performed here. Only a
//! verified platform guard may construct the identity used to admit writes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FileIdentity {
    Unix { device: i64, inode: i64 },
    Windows { volume: u64, file_id: [u8; 16] },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct IdentityColumns {
    pub device: Option<i64>,
    pub inode: Option<i64>,
    pub volume: Option<[u8; 8]>,
    pub file_id: Option<[u8; 16]>,
}

impl FileIdentity {
    pub(crate) fn from_unix(device: u64, inode: u64) -> Option<Self> {
        Self::from_legacy_unix(i64::try_from(device).ok()?, i64::try_from(inode).ok()?)
    }

    fn from_legacy_unix(device: i64, inode: i64) -> Option<Self> {
        Self::from_columns("unix", IdentityColumns {
            device: Some(device), inode: Some(inode), volume: None, file_id: None,
        })
    }

    pub(crate) fn legacy_unix_columns(self) -> Option<(i64, i64)> {
        let (kind, columns) = self.columns()?;
        if kind != "unix" {
            return None;
        }
        Some((columns.device?, columns.inode?))
    }

    /// Preserve the existing Unix writer's checked nonnegative i64 contract.
    /// Windows instead preserves all 64 bits of volume and all 128 of FILE_ID.
    pub(crate) fn columns(self) -> Option<(&'static str, IdentityColumns)> {
        let empty = IdentityColumns { device: None, inode: None, volume: None, file_id: None };
        match self {
            Self::Unix { device, inode } if device >= 0 && inode >= 0 =>
                Some(("unix", IdentityColumns { device: Some(device), inode: Some(inode), ..empty })),
            Self::Unix { .. } => None,
            Self::Windows { volume, file_id } =>
                Some(("windows", IdentityColumns { volume: Some(volume.to_be_bytes()), file_id: Some(file_id), ..empty })),
        }
    }

    pub(crate) fn from_columns(kind: &str, columns: IdentityColumns) -> Option<Self> {
        match (kind, columns.device, columns.inode, columns.volume, columns.file_id) {
            ("unix", Some(device), Some(inode), None, None) if device >= 0 && inode >= 0 =>
                Some(Self::Unix { device, inode }),
            ("windows", None, None, Some(volume), Some(file_id)) =>
                Some(Self::Windows { volume: u64::from_be_bytes(volume), file_id }),
            _ => None,
        }
    }
}

/// The generation and both file identities are the indivisible binding.
/// A matching gate alone is not sufficient to admit a different database.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AuthorityBinding {
    pub generation: String,
    pub gate: FileIdentity,
    pub database: FileIdentity,
}

impl AuthorityBinding {
    pub(crate) fn from_unix(
        generation: &str,
        gate: (u64, u64),
        database: (u64, u64),
    ) -> Option<Self> {
        Some(Self {
            generation: generation.to_owned(),
            gate: FileIdentity::from_unix(gate.0, gate.1)?,
            database: FileIdentity::from_unix(database.0, database.1)?,
        })
    }

    /// The deployed v3-v5 read path. Do not select v6-only columns, migrate,
    /// or infer a Windows identity from the legacy signed columns.
    pub(crate) fn read_legacy(connection: &rusqlite::Connection) -> rusqlite::Result<Option<Self>> {
        use rusqlite::OptionalExtension;
        let row: Option<(String, i64, i64, i64, i64)> = connection.query_row(
            "SELECT generation,gate_device,gate_inode,database_device,database_inode FROM humanstop_authority WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ).optional()?;
        Ok(row.and_then(|(generation, gd, gi, dd, di)| Some(Self {
            generation,
            gate: FileIdentity::from_legacy_unix(gd, gi)?,
            database: FileIdentity::from_legacy_unix(dd, di)?,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_roundtrip_and_platform_separation() {
        let unix = FileIdentity::Unix { device: i64::MAX, inode: i64::MAX };
        let windows = FileIdentity::Windows { volume: u64::MAX, file_id: [0xff; 16] };
        for identity in [unix, windows] {
            let (kind, columns) = identity.columns().unwrap();
            assert_eq!(FileIdentity::from_columns(kind, columns), Some(identity));
            let other = if kind == "unix" { "windows" } else { "unix" };
            assert_eq!(FileIdentity::from_columns(other, columns), None);
        }
        let mut high = [1; 16];
        let low = high;
        high[0] = 2;
        assert_ne!(FileIdentity::Windows { volume: 1, file_id: high }.columns(),
                   FileIdentity::Windows { volume: 1, file_id: low }.columns());
        assert_eq!(FileIdentity::Unix { device: -1, inode: 1 }.columns(), None);
    }
    #[test]
    fn deployed_legacy_binding_compares_both_files_and_generation() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        connection.execute_batch("CREATE TABLE humanstop_authority(singleton INTEGER PRIMARY KEY, generation TEXT NOT NULL, gate_device INTEGER NOT NULL, gate_inode INTEGER NOT NULL, database_device INTEGER NOT NULL, database_inode INTEGER NOT NULL, created_at TEXT NOT NULL) STRICT; PRAGMA user_version=5;").unwrap();
        assert_eq!(AuthorityBinding::read_legacy(&connection).unwrap(), None);
        connection.execute("INSERT INTO humanstop_authority VALUES(1,'generation',2,3,4,5,'now')", []).unwrap();
        let correct = AuthorityBinding::from_unix("generation", (2,3), (4,5)).unwrap();
        assert_eq!(AuthorityBinding::read_legacy(&connection).unwrap(), Some(correct.clone()));
        for wrong in [
            AuthorityBinding::from_unix("other", (2,3), (4,5)).unwrap(),
            AuthorityBinding::from_unix("generation", (2,4), (4,5)).unwrap(),
            AuthorityBinding::from_unix("generation", (2,3), (4,6)).unwrap(),
        ] {
            assert_ne!(AuthorityBinding::read_legacy(&connection).unwrap(), Some(wrong));
        }
        assert_eq!(correct.gate.legacy_unix_columns(), Some((2,3)));
        assert_eq!(correct.database.legacy_unix_columns(), Some((4,5)));
        assert!(AuthorityBinding::from_unix("generation", (u64::MAX,3), (4,5)).is_none());
        assert_eq!(FileIdentity::Windows { volume: 2, file_id: [3; 16] }.legacy_unix_columns(), None);
        connection.execute("UPDATE humanstop_authority SET database_inode=-1", []).unwrap();
        assert_eq!(AuthorityBinding::read_legacy(&connection).unwrap(), None);
        let version: i64 = connection.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, 5);
    }
}
