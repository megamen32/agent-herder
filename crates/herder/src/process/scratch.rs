//! Opt-in scratch for one installed local execution store. The store's own
//! receipts are the reservation authority; there is no second allocator ledger.
use super::{
    CompletionReason, CompletionReceipt, ExecutionRecord, ExecutionRequest, ExecutionStore,
    scratch_policy::{self, Budget, Observation},
    storage::{FileLock, atomic_json, lock, open_private, read_json},
    unix_millis,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{self, DirBuilder},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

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
    fn verify(&self) -> io::Result<()> {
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
    fn verify(&self, store: &ExecutionStore) -> io::Result<()> {
        self.validate()?;
        if self.execution_store.path != store.root() {
            return Err(invalid("scratch policy belongs to another execution store"));
        }
        self.execution_store.verify()?;
        self.scratch_root.verify()
    }
    fn budget(&self) -> Budget {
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

#[derive(Debug)]
struct StorageFailure {
    reason: CompletionReason,
    detail: String,
}
impl std::fmt::Display for StorageFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.detail.fmt(f)
    }
}
impl std::error::Error for StorageFailure {}
fn failure(reason: CompletionReason, error: impl ToString) -> io::Error {
    io::Error::other(StorageFailure {
        reason,
        detail: error.to_string(),
    })
}
/// Existing lease hook errors retain their old classification; only our typed
/// storage errors select a storage outcome. This function performs no effects.
pub(crate) fn hook_failure_reason(error: &io::Error) -> CompletionReason {
    error
        .get_ref()
        .and_then(|v| v.downcast_ref::<StorageFailure>())
        .map_or(CompletionReason::LeaseLost, |v| v.reason)
}
fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn digest<T: Serialize>(value: &T) -> io::Result<String> {
    Ok(hex(&Sha256::digest(
        serde_json::to_vec(value).map_err(|e| invalid(e.to_string()))?,
    )))
}
fn request(record: &ExecutionRecord) -> Option<&ScratchRequest> {
    match &record.request {
        ExecutionRequest::Start(r) => r.scratch.as_ref(),
        _ => None,
    }
}
/// A terminal receipt can appear after the record snapshot was read. Retain the
/// full peak for that observation instead of calling an ordinary finish race a
/// corrupt execution. Only a matching immutable pair releases the reservation.
fn reservation_stopped(
    recorded: Option<&CompletionReceipt>,
    durable: Option<&CompletionReceipt>,
    execution_ref: &str,
    node_ref: &str,
) -> io::Result<bool> {
    match (recorded, durable) {
        (None, None) => Ok(false),
        (None, Some(receipt))
            if receipt.execution_ref == execution_ref && receipt.node_ref == node_ref =>
        {
            Ok(false)
        }
        (Some(recorded), Some(receipt))
            if recorded == receipt
                && receipt.execution_ref == execution_ref
                && receipt.node_ref == node_ref =>
        {
            Ok(scratch_policy::tree_stopped(
                receipt.tree_complete,
                receipt.process_may_be_running,
            ))
        }
        _ => Err(invalid("scratch reservation completion identity mismatch")),
    }
}
fn cleanup_is_pending(
    allocation_exists: Option<bool>,
    has_receipt: bool,
    state: Option<&ScratchCleanupState>,
) -> bool {
    has_receipt
        && match allocation_exists {
            Some(false) => false,
            None => true,
            Some(true) => !matches!(
                state,
                Some(ScratchCleanupState::Marked | ScratchCleanupState::AlreadyAbsent)
            ),
        }
}
fn available_bytes(path: &Path) -> io::Result<u64> {
    let cpath = CString::new(path.as_os_str().as_bytes()).map_err(|e| invalid(e.to_string()))?;
    let mut value = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(cpath.as_ptr(), value.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let value = unsafe { value.assume_init() };
    u64::try_from(u128::from(value.f_bavail) * u128::from(value.f_frsize))
        .map_err(|_| invalid("free-space observation overflow"))
}

impl ExecutionStore {
    pub(crate) fn scratch_status(&self, record: &ExecutionRecord) -> Option<ScratchStatus> {
        let requested = request(record)?;
        let allocation = self.scratch_allocation(&record.execution_ref);
        let cleanup: io::Result<Option<ScratchCleanup>> = (|| match read_json(
            &self
                .execution_directory(&record.execution_ref)?
                .join("scratch-cleanup.json"),
        ) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        })();
        let observation_error = allocation
            .as_ref()
            .err()
            .or_else(|| cleanup.as_ref().err())
            .map(ToString::to_string);
        let allocation_exists = allocation.as_ref().ok().map(Option::is_some);
        let allocation = allocation.ok().flatten();
        let cleanup_state = cleanup.ok().flatten().map(|c| c.state);
        let cleanup_pending = cleanup_is_pending(
            allocation_exists,
            record.receipt.is_some(),
            cleanup_state.as_ref(),
        );
        Some(ScratchStatus {
            policy_ref: requested.policy_ref.clone(),
            peak_bytes: requested.peak_bytes,
            path: allocation.map(|a| a.directory.path),
            cleanup_state,
            cleanup_pending,
            detail: record
                .finalization_error
                .clone()
                .or(observation_error)
                .or_else(|| record.receipt.as_ref().and_then(|r| r.detail.clone())),
        })
    }
    /// Enrollment is immutable for this store. Other stores are not a shared
    /// reservation authority, even when they happen to use the same filesystem.
    pub fn install_scratch_policy(&self, policy: &ScratchPolicy) -> io::Result<()> {
        policy.verify(self)?;
        verify_marker_program(policy)?;
        let _guard = lock(&self.root().join("store.lock"), true)?.expect("blocking lock");
        let path = self.root().join("scratch-policy.json");
        match read_json::<ScratchPolicy>(&path) {
            Ok(existing) if existing == *policy => Ok(()),
            Ok(_) => Err(invalid(
                "execution store already enrolled with a different scratch policy",
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => atomic_json(&path, policy),
            Err(e) => Err(e),
        }
    }
    fn scratch_policy(&self) -> io::Result<ScratchPolicy> {
        let policy: ScratchPolicy = read_json(&self.root().join("scratch-policy.json"))?;
        policy.verify(self)?;
        Ok(policy)
    }
    pub fn scratch_allocation(&self, execution_ref: &str) -> io::Result<Option<ScratchAllocation>> {
        match read_json(
            &self
                .execution_directory(execution_ref)?
                .join("scratch.json"),
        ) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn validate_allocation(
        &self,
        record: &ExecutionRecord,
        allocation: &ScratchAllocation,
        policy: &ScratchPolicy,
    ) -> io::Result<()> {
        let expected = request(record)
            .ok_or_else(|| invalid("scratch allocation without a local scratch request"))?;
        if allocation.version != 1
            || allocation.execution_ref != record.execution_ref
            || allocation.policy_sha256 != digest(policy)?
            || expected.policy_ref != policy.policy_ref
            || allocation.peak_bytes != expected.peak_bytes
            || allocation.directory.path.parent() != Some(policy.scratch_root.path.as_path())
            || !allocation
                .directory
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    scratch_policy::allocation_name_matches(&record.execution_ref, name)
                })
            || allocation.directory.device != policy.scratch_root.device
        {
            return Err(invalid("scratch allocation identity mismatch"));
        }
        Ok(())
    }
    fn reserve_scratch(
        &self,
        record: &ExecutionRecord,
    ) -> io::Result<(ScratchPolicy, ScratchAllocation, FileLock)> {
        let _admission = lock(&self.root().join("store.lock"), true)?.expect("blocking lock");
        let policy = self.scratch_policy()?;
        let requested = request(record).ok_or_else(|| invalid("scratch request missing"))?;
        requested.validate()?;
        if requested.policy_ref != policy.policy_ref
            || self.scratch_allocation(&record.execution_ref)?.is_some()
        {
            return Err(invalid(
                "scratch policy mismatch or allocation already admitted; never replay",
            ));
        }
        let mut reserved_bytes = 0u64;
        for entry in fs::read_dir(self.root())? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !name.starts_with("exec-") {
                continue;
            }
            let Some(allocation) = self.scratch_allocation(&name)? else {
                continue;
            };
            let other = self.load_record(&name)?;
            self.validate_allocation(&other, &allocation, &policy)?;
            let durable = match read_json::<CompletionReceipt>(
                &self.execution_directory(&name)?.join("receipt.json"),
            ) {
                Ok(receipt) => Some(receipt),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            let terminal = reservation_stopped(
                other.receipt.as_ref(),
                durable.as_ref(),
                &name,
                other.executor_node_ref(),
            )?;
            if !terminal {
                reserved_bytes = reserved_bytes
                    .checked_add(allocation.peak_bytes)
                    .ok_or_else(|| invalid("scratch reservation sum overflow"))?;
            }
        }
        let observation = Observation {
            available_bytes: available_bytes(&policy.scratch_root.path)?,
            reserved_bytes,
        };
        scratch_policy::admit(policy.budget(), observation, requested.peak_bytes).map_err(
            |reason| {
                invalid(format!(
                    "storage admission denied: {reason:?}; available={}, reserved={}, requested={}",
                    observation.available_bytes, reserved_bytes, requested.peak_bytes
                ))
            },
        )?;
        let name = scratch_policy::allocation_basename(&record.execution_ref)
            .ok_or_else(|| invalid("invalid execution reference for scratch"))?;
        let path = policy.scratch_root.path.join(name);
        // Existing paths, including interrupted pre-admission paths, are never
        // adopted or emptied. No payload starts before scratch.json is durable.
        DirBuilder::new().mode(0o700).create(&path)?;
        let directory = DirectoryIdentity::capture(&path)?;
        let guard =
            lock(&path.join(".cleanup.lock"), false)?.ok_or_else(|| invalid("scratch is busy"))?;
        let allocation = ScratchAllocation {
            version: 1,
            execution_ref: record.execution_ref.clone(),
            policy_sha256: digest(&policy)?,
            peak_bytes: requested.peak_bytes,
            admitted_at_unix_ms: unix_millis()?,
            directory,
        };
        self.validate_allocation(record, &allocation, &policy)?;
        atomic_json(
            &self
                .execution_directory(&record.execution_ref)?
                .join("scratch.json"),
            &allocation,
        )?;
        fs::File::open(&policy.scratch_root.path)?.sync_all()?;
        Ok((policy, allocation, guard))
    }
}

/// Imperative adapter held by the original native worker, never by a prompt or
/// a helper command. A crash leaves unmarked scratch and a full reservation.
pub struct ScratchHooks {
    store: ExecutionStore,
    active: Option<(ScratchPolicy, ScratchAllocation, FileLock)>,
    last_observation: Option<Instant>,
}
impl ScratchHooks {
    pub fn new(store: &ExecutionStore) -> Self {
        Self {
            store: store.clone(),
            active: None,
            last_observation: None,
        }
    }
    pub fn directory(&self) -> Option<&Path> {
        self.active
            .as_ref()
            .map(|(_, a, _)| a.directory.path.as_path())
    }
    pub fn before_spawn(&mut self, record: &ExecutionRecord) -> io::Result<()> {
        if request(record).is_none() {
            return Ok(());
        }
        self.active = Some(
            self.store
                .reserve_scratch(record)
                .map_err(|e| failure(CompletionReason::StorageDenied, e))?,
        );
        Ok(())
    }
    pub fn tick(&mut self) -> io::Result<()> {
        let Some((policy, allocation, _)) = &self.active else {
            return Ok(());
        };
        if self
            .last_observation
            .is_some_and(|last| last.elapsed() < Duration::from_secs(1))
        {
            return Ok(());
        }
        self.last_observation = Some(Instant::now());
        let observed = (|| {
            policy.verify(&self.store)?;
            allocation.directory.verify()?;
            available_bytes(&policy.scratch_root.path)
        })()
        .map_err(|e| failure(CompletionReason::StoragePressure, e))?;
        if scratch_policy::under_pressure(observed, policy.minimum_available_bytes) {
            return Err(failure(
                CompletionReason::StoragePressure,
                "installed free-space floor reached; stopping this owned tree",
            ));
        }
        Ok(())
    }
    pub fn terminal(
        &mut self,
        record: &ExecutionRecord,
        receipt: &CompletionReceipt,
    ) -> io::Result<()> {
        if request(record).is_none() {
            return Ok(());
        }
        let execution_dir = self.store.execution_directory(&record.execution_ref)?;
        let durable: CompletionReceipt = read_json(&execution_dir.join("receipt.json"))?;
        if durable != *receipt
            || durable.execution_ref != record.execution_ref
            || durable.node_ref != record.executor_node_ref()
        {
            return Err(invalid(
                "scratch finalization requires the exact durable completion receipt",
            ));
        }
        if !scratch_policy::tree_stopped(durable.tree_complete, durable.process_may_be_running) {
            return Err(invalid(
                "scratch cleanup pending: original process tree is not proven stopped",
            ));
        }
        let Some(allocation) = self.store.scratch_allocation(&record.execution_ref)? else {
            // Rejected or cancelled before admission: there is no scratch to mark.
            return Ok(());
        };
        let policy = self.store.scratch_policy()?;
        self.store
            .validate_allocation(record, &allocation, &policy)?;
        // The marker CLI takes this same lock. Close ours only after exact tree
        // proof, before invoking it; a finalization retry cannot spawn a payload.
        self.active = None;
        let _finalizer =
            lock(&execution_dir.join("scratch-finalize.lock"), true)?.expect("blocking lock");
        finalize_scratch(&policy, &allocation, &durable, &execution_dir)
    }
}

fn verify_marker_program(policy: &ScratchPolicy) -> io::Result<()> {
    let path = &policy.marker_program;
    let metadata = fs::symlink_metadata(path)?;
    if fs::canonicalize(path)? != *path
        || !metadata.is_file()
        || metadata.mode() & 0o022 != 0
        || ![0, unsafe { libc::geteuid() }].contains(&metadata.uid())
        || hex(&Sha256::digest(fs::read(path)?)) != policy.marker_sha256
    {
        return Err(invalid("installed marker finalizer identity changed"));
    }
    Ok(())
}

struct Marker {
    sha256: String,
    delete_after_unix_ms: u64,
    modified_at_unix_ms: u64,
}
fn read_marker(path: &Path, marker_owner: &str) -> io::Result<Option<Marker>> {
    let mut file = match open_private(&path.join(".cleanup.json"), false, false) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    let modified_at_unix_ms = file
        .metadata()?
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| invalid(e.to_string()))?
        .as_millis()
        .try_into()
        .map_err(|_| invalid("marker time overflow"))?;
    (&mut file).take(16_385).read_to_end(&mut bytes)?;
    if bytes.len() > 16_384 {
        return Err(invalid("scratch marker is too large"));
    }
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| invalid(e.to_string()))?;
    if !valid_marker(&value, marker_owner) {
        return Err(invalid(
            "existing scratch marker does not match this finished execution",
        ));
    }
    let delete_after_unix_ms = chrono::DateTime::parse_from_rfc3339(
        value["delete_after"].as_str().expect("validated marker"),
    )
    .map_err(|e| invalid(e.to_string()))?
    .timestamp_millis()
    .try_into()
    .map_err(|_| invalid("marker deadline predates Unix epoch"))?;
    Ok(Some(Marker {
        sha256: hex(&Sha256::digest(bytes)),
        delete_after_unix_ms,
        modified_at_unix_ms,
    }))
}
fn valid_marker(value: &serde_json::Value, execution_ref: &str) -> bool {
    value["version"] == 1
        && value["owner"].as_str() == Some(execution_ref)
        && value["state"] == "finished"
        && value["reproducible"] == true
        && value["delete_after"]
            .as_str()
            .is_some_and(|v| chrono::DateTime::parse_from_rfc3339(v).is_ok())
        && value.as_object().is_some_and(|v| {
            v.keys().all(|k| {
                [
                    "version",
                    "owner",
                    "state",
                    "reproducible",
                    "delete_after",
                    "reason",
                ]
                .contains(&k.as_str())
            })
        })
}
fn marker_matches_attempt(
    marker: &Marker,
    attempt: &MarkerAttempt,
    completed_at_unix_ms: u64,
) -> bool {
    // The existing CLI computes now + hours. Bound its launch/rounding skew;
    // another or stale marker is never repaired by overwriting its deadline.
    marker.modified_at_unix_ms >= attempt.started_at_unix_ms.saturating_sub(1000)
        && marker.modified_at_unix_ms >= completed_at_unix_ms.saturating_sub(1000)
        && marker.delete_after_unix_ms >= attempt.expected_delete_after_unix_ms.saturating_sub(1000)
        && marker.delete_after_unix_ms
            <= attempt.expected_delete_after_unix_ms.saturating_add(60_000)
}
fn finalize_scratch(
    policy: &ScratchPolicy,
    allocation: &ScratchAllocation,
    receipt: &CompletionReceipt,
    execution_dir: &Path,
) -> io::Result<()> {
    let path = execution_dir.join("scratch-cleanup.json");
    let allocation_sha256 = digest(allocation)?;
    let completion_sha256 = digest(receipt)?;
    let mut cleanup: ScratchCleanup = match read_json(&path) {
        Ok(existing) => existing,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let pending_at_unix_ms = unix_millis()?;
            let retention_deadline_unix_ms = pending_at_unix_ms
                .checked_add(u64::from(policy.retention_hours) * 3_600_000)
                .ok_or_else(|| invalid("scratch retention deadline overflow"))?;
            let pending = ScratchCleanup {
                version: 1,
                allocation_sha256: allocation_sha256.clone(),
                completion_sha256: completion_sha256.clone(),
                state: ScratchCleanupState::Pending,
                pending_at_unix_ms,
                retention_deadline_unix_ms,
                marker_attempt: None,
                marker_sha256: None,
            };
            atomic_json(&path, &pending)?;
            pending
        }
        Err(e) => return Err(e),
    };
    if cleanup.version != 1
        || cleanup.allocation_sha256 != allocation_sha256
        || cleanup.completion_sha256 != completion_sha256
    {
        return Err(invalid("scratch cleanup receipt identity mismatch"));
    }
    match allocation.directory.verify() {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if cleanup.state == ScratchCleanupState::Pending {
                cleanup.state = ScratchCleanupState::AlreadyAbsent;
                atomic_json(&path, &cleanup)?;
            }
            return Ok(());
        }
        Err(e) => return Err(e),
    }
    let marker_owner = format!("{}:{}", allocation.execution_ref, completion_sha256);
    let existing = read_marker(&allocation.directory.path, &marker_owner)?;
    if cleanup.state != ScratchCleanupState::Pending {
        if cleanup.state == ScratchCleanupState::Marked
            && existing
                .as_ref()
                .is_some_and(|m| cleanup.marker_sha256.as_ref() == Some(&m.sha256))
        {
            return Ok(());
        }
        return Err(invalid(
            "finished scratch or marker changed after finalization",
        ));
    }
    let marker = if let Some(marker) = existing {
        // Crash after marker write but before acknowledgement: adopt the same
        // marker without extending its retention or invoking the command again.
        let attempt = cleanup
            .marker_attempt
            .as_ref()
            .ok_or_else(|| invalid("marker predates this cleanup attempt; refusing adoption"))?;
        if !marker_matches_attempt(&marker, attempt, receipt.finished_at_unix_ms) {
            return Err(invalid(
                "marker timing does not match the durable cleanup attempt",
            ));
        }
        marker
    } else {
        verify_marker_program(policy)?;
        let started_at_unix_ms = unix_millis()?;
        let expected_delete_after_unix_ms =
            cleanup.retention_deadline_unix_ms.max(started_at_unix_ms);
        cleanup.marker_attempt = Some(MarkerAttempt {
            started_at_unix_ms,
            expected_delete_after_unix_ms,
        });
        atomic_json(&path, &cleanup)?;
        let remaining_hours =
            (expected_delete_after_unix_ms - started_at_unix_ms) as f64 / 3_600_000.0;
        let output = Command::new("/usr/bin/python3")
            .arg(&policy.marker_program)
            .arg("mark")
            .arg(&allocation.directory.path)
            .arg("--root")
            .arg(&policy.scratch_root.path)
            .arg("--owner")
            .arg(&marker_owner)
            .arg("--hours")
            .arg(remaining_hours.to_string())
            .arg("--reproducible")
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "scratch cleanup pending: marker exited {}",
                output.status
            )));
        }
        allocation.directory.verify()?;
        let marker = read_marker(&allocation.directory.path, &marker_owner)?
            .ok_or_else(|| invalid("marker finalizer produced no valid marker"))?;
        if !marker_matches_attempt(
            &marker,
            cleanup.marker_attempt.as_ref().expect("persisted attempt"),
            receipt.finished_at_unix_ms,
        ) {
            return Err(invalid(
                "marker finalizer produced an incompatible retention deadline",
            ));
        }
        marker
    };
    // The installed CLI fsyncs its file before rename; make that rename durable
    // in the scratch directory before acknowledging it in ExecutionStore.
    allocation.directory.verify()?;
    fs::File::open(&allocation.directory.path)?.sync_all()?;
    cleanup.state = ScratchCleanupState::Marked;
    cleanup.marker_sha256 = Some(marker.sha256);
    atomic_json(&path, &cleanup)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_receipt_published_between_snapshots_conservatively_keeps_the_peak() {
        let receipt = CompletionReceipt {
            execution_ref: "exec-one".into(),
            node_ref: "node".into(),
            reason: CompletionReason::Exited,
            started_at_unix_ms: Some(1),
            finished_at_unix_ms: 2,
            exit_code: Some(0),
            signal: None,
            descendant_failure: false,
            tree_complete: true,
            process_may_be_running: false,
            evidence_source: "original-tree".into(),
            stdout_path: "/store/stdout".into(),
            stderr_path: "/store/stderr".into(),
            detail: None,
            io_result: None,
        };
        // load_record saw no receipt; finish() published it before the second read.
        assert!(!reservation_stopped(None, Some(&receipt), "exec-one", "node").unwrap());
        assert!(reservation_stopped(Some(&receipt), Some(&receipt), "exec-one", "node").unwrap());
        assert!(reservation_stopped(None, Some(&receipt), "exec-other", "node").is_err());
        assert!(reservation_stopped(Some(&receipt), None, "exec-one", "node").is_err());
    }
    #[test]
    fn unreadable_allocation_status_is_pending_not_proven_absent() {
        assert!(cleanup_is_pending(None, true, None));
        assert!(cleanup_is_pending(
            None,
            true,
            Some(&ScratchCleanupState::Marked)
        ));
        assert!(!cleanup_is_pending(Some(false), true, None));
        assert!(cleanup_is_pending(
            Some(true),
            true,
            Some(&ScratchCleanupState::Pending)
        ));
        assert!(!cleanup_is_pending(
            Some(true),
            true,
            Some(&ScratchCleanupState::Marked)
        ));
        assert!(!cleanup_is_pending(Some(true), false, None));
    }
    #[test]
    fn only_typed_storage_errors_change_the_old_lease_classification() {
        assert_eq!(
            hook_failure_reason(&io::Error::other("ordinary renewal failure")),
            CompletionReason::LeaseLost
        );
        assert_eq!(
            hook_failure_reason(&failure(CompletionReason::StorageDenied, "budget")),
            CompletionReason::StorageDenied
        );
        assert_eq!(
            hook_failure_reason(&failure(CompletionReason::StoragePressure, "floor")),
            CompletionReason::StoragePressure
        );
    }
    #[test]
    fn markers_must_belong_to_the_same_finished_reproducible_execution() {
        let marker = serde_json::json!({"version":1,"owner":"exec-one","state":"finished","reproducible":true,"delete_after":"2026-12-12T00:00:00Z"});
        assert!(valid_marker(&marker, "exec-one"));
        assert!(!valid_marker(&marker, "exec-other"));
        for (key, value) in [
            ("state", serde_json::json!("running")),
            ("reproducible", serde_json::json!(false)),
            ("delete_after", serde_json::json!("never")),
            ("path", serde_json::json!("/outside")),
        ] {
            let mut changed = marker.clone();
            changed[key] = value;
            assert!(!valid_marker(&changed, "exec-one"));
        }
    }
    #[test]
    fn marker_recovery_is_bound_to_the_original_attempt_and_retention() {
        let attempt = MarkerAttempt {
            started_at_unix_ms: 10_000,
            expected_delete_after_unix_ms: 20_000,
        };
        let marker = Marker {
            sha256: "receipt".into(),
            delete_after_unix_ms: 20_050,
            modified_at_unix_ms: 10_050,
        };
        assert!(marker_matches_attempt(&marker, &attempt, 9_000));
        assert!(!marker_matches_attempt(
            &Marker {
                modified_at_unix_ms: 100,
                ..marker
            },
            &attempt,
            9_000
        ));
        let stale_deadline = Marker {
            sha256: "old".into(),
            delete_after_unix_ms: 5_000,
            modified_at_unix_ms: 10_050,
        };
        assert!(!marker_matches_attempt(&stale_deadline, &attempt, 9_000));
        let extended_deadline = Marker {
            delete_after_unix_ms: 81_000,
            ..stale_deadline
        };
        assert!(!marker_matches_attempt(&extended_deadline, &attempt, 9_000));
    }
    #[test]
    fn request_has_no_caller_selected_cleanup_path() {
        assert!(
            serde_json::from_value::<ScratchRequest>(
                serde_json::json!({"policy_ref":"owned","peak_bytes":1,"root":"/arbitrary"})
            )
            .is_err()
        );
        assert!(
            ScratchRequest {
                policy_ref: "owned".into(),
                peak_bytes: 0
            }
            .validate()
            .is_err()
        );
    }
    #[test]
    fn installed_roots_must_be_disjoint_and_on_the_same_filesystem() {
        let policy = ScratchPolicy {
            version: 1,
            policy_ref: "owned".into(),
            execution_store: DirectoryIdentity {
                path: "/owned/executions".into(),
                device: 1,
                inode: 2,
            },
            scratch_root: DirectoryIdentity {
                path: "/owned/.tmp/expiring".into(),
                device: 1,
                inode: 3,
            },
            minimum_available_bytes: 1,
            max_task_bytes: 2,
            max_reserved_bytes: 4,
            retention_hours: 24,
            marker_program: "/usr/local/libexec/marker.py".into(),
            marker_sha256: "a".repeat(64),
        };
        assert!(policy.validate().is_ok());
        let mut nested = policy.clone();
        nested.execution_store.path = "/owned/.tmp/expiring/executions".into();
        assert!(nested.validate().is_err());
        let mut containing = policy.clone();
        containing.execution_store.path = "/owned".into();
        assert!(containing.validate().is_err());
        let mut other_device = policy.clone();
        other_device.scratch_root.device = 2;
        assert!(other_device.validate().is_err());
        let mut arbitrary = policy.clone();
        arbitrary.scratch_root.path = "/owned/arbitrary".into();
        assert!(arbitrary.validate().is_err());
        let mut removable_finalizer = policy.clone();
        removable_finalizer.marker_program = policy.scratch_root.path.join("marker.py");
        assert!(removable_finalizer.validate().is_err());
    }
}
