//! Storage representation for the candidate portable stop-authority schema.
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
}
