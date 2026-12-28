use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScratchRequest {
    /// A policy installed by the runtime owner, never a caller-selected path.
    pub policy_ref: String,
    /// Conservative peak; retained in full until the original tree is stopped.
    pub peak_bytes: u64,
}
impl ScratchRequest {
    pub fn validate(&self) -> io::Result<()> {
        if self.policy_ref.is_empty()
            || self.policy_ref.len() > 128
            || self.policy_ref.contains('\0')
            || self.peak_bytes == 0
        {
            return Err(invalid("invalid scratch request"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryIdentity {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
}
impl DirectoryIdentity {
    pub fn capture(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if !path.is_absolute()
            || fs::canonicalize(path)? != path
            || !metadata.is_dir()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o022 != 0
        {
            return Err(invalid(
                "scratch directory must be canonical, owned, and not group/world writable",
            ));
        }
        Ok(Self {
            path: path.into(),
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    pub(super) fn verify(&self) -> io::Result<()> {
        if Self::capture(&self.path)? != *self {
            return Err(invalid("scratch directory identity changed"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScratchPolicy {
    pub version: u8,
    pub policy_ref: String,
    pub execution_store: DirectoryIdentity,
    pub scratch_root: DirectoryIdentity,
    pub minimum_available_bytes: u64,
    pub max_task_bytes: u64,
    pub max_reserved_bytes: u64,
    pub retention_hours: u16,
    /// Existing installed marker finalizer, pinned with the native runtime pair.
    pub marker_program: PathBuf,
    pub marker_sha256: String,
}
impl ScratchPolicy {
    /// Pure configuration rules. Probing paths belongs to verify(), below.
    pub fn validate(&self) -> io::Result<()> {
        let root = &self.scratch_root.path;
        let store = &self.execution_store.path;
        if self.version != 1
            || self.policy_ref.is_empty()
            || self.policy_ref.len() > 128
            || self.policy_ref.contains('\0')
            || !root.is_absolute()
            || !store.is_absolute()
            || root.file_name().and_then(|v| v.to_str()) != Some("expiring")
            || root
                .parent()
                .and_then(Path::file_name)
                .and_then(|v| v.to_str())
                != Some(".tmp")
            || root.starts_with(store)
            || store.starts_with(root)
            || self.scratch_root.device != self.execution_store.device
            || self.max_task_bytes == 0
            || self.max_task_bytes > self.max_reserved_bytes
            || self.retention_hours > 168
            || !self.marker_program.is_absolute()
            || self.marker_program.starts_with(root)
            || self.marker_sha256.len() != 64
            || !self.marker_sha256.bytes().all(|v| v.is_ascii_hexdigit())
        {
            return Err(invalid("invalid installed scratch policy"));
        }
        Ok(())
    }
    pub(super) fn verify(&self, store: &ExecutionStore) -> io::Result<()> {
        self.validate()?;
        if self.execution_store.path != store.root() {
            return Err(invalid("scratch policy belongs to another execution store"));
        }
        self.execution_store.verify()?;
        self.scratch_root.verify()
    }
    pub(super) fn budget(&self) -> Budget {
        Budget {
            reserve_bytes: self.minimum_available_bytes,
            max_task_bytes: self.max_task_bytes,
            max_reserved_bytes: self.max_reserved_bytes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScratchAllocation {
    pub version: u8,
    pub execution_ref: String,
    pub policy_sha256: String,
    pub peak_bytes: u64,
    pub admitted_at_unix_ms: u64,
    pub directory: DirectoryIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScratchCleanupState {
    Pending,
    Marked,
    AlreadyAbsent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarkerAttempt {
    pub started_at_unix_ms: u64,
    pub expected_delete_after_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScratchCleanup {
    pub version: u8,
    pub allocation_sha256: String,
    pub completion_sha256: String,
    pub state: ScratchCleanupState,
    pub pending_at_unix_ms: u64,
    pub retention_deadline_unix_ms: u64,
    pub marker_attempt: Option<MarkerAttempt>,
    pub marker_sha256: Option<String>,
}

/// Optional advisory metadata in the existing authenticated execution status.
/// Reading it cannot admit a writer, release a reservation, or mark scratch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScratchStatus {
    pub policy_ref: String,
    pub peak_bytes: u64,
    pub path: Option<PathBuf>,
    pub cleanup_state: Option<ScratchCleanupState>,
    pub cleanup_pending: bool,
    pub detail: Option<String>,
}
